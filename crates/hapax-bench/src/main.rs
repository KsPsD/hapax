//! hapax-bench — 공개 벤치마크를 받고, tantivy 기준선으로 TREC run 을 만든다.
//!
//! ```sh
//! hapax-bench fetch                                  # MIRACL-ko 받기·검증 (~226 MB)
//! hapax-bench index --arm m                          # 기준선 색인
//! hapax-bench search --arm m --split dev             # run → $CACHE/runs/miracl-ko-dev-m.run
//! hapax-eval eval --qrels $CACHE/miracl-ko/qrels/dev.tsv --run $CACHE/runs/miracl-ko-dev-m.run
//! ```
//!
//! hapax 엔진(`hapax-core`)으로 같은 말뭉치를 색인·검색하고 oracle 과 대조한다:
//!
//! ```sh
//! hapax-bench core-index --arm m                                   # → $CACHE/miracl-ko/core-m.idx
//! hapax-bench core-search --arm m --split dev --k1 0.9 --b 0.4      # TREC run
//! hapax-bench core-oracle-check --arm m --split train --split dev   # 엔진 top-100 = oracle top-100
//! hapax-bench core-prune-check --arm m --split train --split dev --k 10 --k 100 \
//!   --scorers registered --strategy maxscore                         # 가지치기 top-k = 전수 top-k(점수 비트까지)
//! hapax-bench core-tune --arm g                                     # train 격자로 (k1, b) 고르기
//! hapax-bench core-fuse --run g.run --run m.run --out rrf.run         # RRF(팔별 top-100, k 60)
//! ```
//!
//! 엔진 명령의 `--arm` 은 ws·m·g·m-mixed 다(g·m-mixed 는 W3 비교 팔이라 tantivy 기준선에는 없다). `hapax` CLI 와
//! `cli-latency`·`cli-incremental` 은 ws·m·m-mixed 다(`hapax_cli::arm::CliArm`).
//!
//! 비공개 노트 말뭉치 평가(출력은 모두 비공개 — `data/private/` 아래나 저장소 밖에만 쓴다):
//!
//! ```sh
//! hapax-bench seeds --sessions <세션 기록 폴더> --root <말뭉치 경로 조각> [--hapax-corpus <이름>] --out seeds.jsonl
//! hapax-bench notes-snapshot --corpus corpus.json   # 노트 폴더를 사본 하나로 얼린다
//! hapax-bench notes-index --corpus corpus.json --arm m
//! hapax-bench notes-search --corpus corpus.json --arm m --topics topics.tsv --out m.run
//! hapax-bench notes-analyze --arm m --topics topics.tsv --out m.tokens.tsv  # 질의 토큰 열(캐시 불필요)
//! hapax-bench notes-core-index  --corpus corpus.json --arm g      # hapax 엔진 팔(ws·m·g·m-mixed)
//! hapax-bench notes-core-search --corpus corpus.json --arm g --k1 0.9 --b 0.4 --topics topics.tsv --out g.run
//! hapax-bench notes-fuse --corpus corpus.json --run g.run --run m.run --out rrf.run
//! hapax-bench pool --corpus corpus.json --topics topics.tsv --run ws.run --run m.run --out-dir packets
//! hapax-bench judge --packets packets --model opus --out judgments/opus   # 묶음마다 새 맥락의 claude -p
//! ```
//!
//! 에이전트 과제 A/B(작업 폴더는 git 저장소 밖에 둔다):
//!
//! ```sh
//! hapax-bench notes-export --corpus corpus.json --out ~/.cache/hapax/ab/export   # 사본을 파일 트리로
//! hapax-bench notes-query --corpus corpus.json --arm ws 검색어                    # 사람이 읽는 hit
//! hapax-bench ab-run --export ~/.cache/hapax/ab/export --tasks needs.tsv --model haiku --out ab/runs   # a·b-mcp
//! hapax-bench ab-score --runs ab/runs --export ~/.cache/hapax/ab/export --qrels all.qrels --tasks needs.tsv --out ab/score
//! hapax-eval paired --a ab/score/reach.a.tsv --b ab/score/reach.b-mcp.tsv
//! ```
//!
//! `hapax` CLI 측정(새 프로세스 1회 왕복·재색인, 집계만 출력):
//!
//! ```sh
//! hapax-bench cli-latency --bin target/release/hapax --corpus notes --arm ws --topics topics.tsv \
//!   --raw ~/.cache/hapax/w2-cli/notes-ws.jsonl
//! # 말뭉치 사본을 실제로 고치며 증분 재색인을 잰다. 사본 루트에 표지 파일(내용 = 사본 경로)이 있어야 하고,
//! # notes-copy 설정의 root 가 그 사본이어야 한다
//! realpath /tmp/notes-copy > /tmp/notes-copy/.hapax-incr-copy
//! hapax-bench cli-incremental --bin target/release/hapax --corpus notes-copy --root /tmp/notes-copy
//! # 질의 하나(기본값 hapax) 대신 질의 목록을 회차마다 돌려 쓴다(snippet 비용은 질의를 따른다)
//! hapax-bench cli-incremental --bin target/release/hapax --corpus notes-copy --root /tmp/notes-copy \
//!   --arm m-mixed --edit modify-1 --trials 60 --topics topics.tsv --raw ~/.cache/hapax/incr.jsonl
//! ```

mod ab;
mod ab_mcp;
mod ab_query;
mod arms;
mod baseline;
mod cli_incremental;
mod cli_latency;
mod engine;
mod field_stats;
mod judge;
mod miracl;
mod notes;
mod pool;
mod prune_check;
mod query;
mod seeds;
#[cfg(test)]
mod testutil;
mod tune;

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use hapax_core::fields::Layout;
use hapax_eval::trec::{Run, write_ranking};

use baseline::{Arm, Morph};
use hapax_cli::arm::CliArm;
use miracl::Split;

#[derive(Parser)]
#[command(
    name = "hapax-bench",
    version,
    about = "MIRACL-ko 를 받아 검증하고 tantivy 기준선 run 을 만든다"
)]
struct Cli {
    /// 캐시 루트(기본: $HAPAX_CACHE → $XDG_CACHE_HOME/hapax → ~/.cache/hapax)
    #[arg(long, global = true)]
    cache: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 매니페스트(datasets/miracl-ko.tsv)대로 받고 크기·sha256 을 대조한다
    Fetch,
    /// 기준선 색인을 새로 만든다(쓰기는 한 스레드·세그먼트 하나라 빌드마다 같다)
    Index {
        #[arg(long, value_enum)]
        arm: Arm,
        /// 형태소 분석 스레드 수(M 팔)
        #[arg(long, default_value_t = 4)]
        threads: usize,
        /// M 팔에서 구두점·기호로 시작하는 토큰을 남긴다(기본은 Nori 처럼 버린다)
        #[arg(long)]
        keep_punct: bool,
    },
    /// 기준선으로 질의를 돌려 TREC run 을 쓴다
    Search {
        #[arg(long, value_enum)]
        arm: Arm,
        #[arg(long, value_enum)]
        split: Split,
        /// 질의당 결과 수(1 이상)
        #[arg(long, default_value_t = 100)]
        k: usize,
        /// run 파일(기본: $CACHE/runs/miracl-ko-<split>-<arm>.run)
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long)]
        keep_punct: bool,
    },
    /// hapax 엔진 색인을 만든다 → $CACHE/miracl-ko/core-<arm>.idx(베이스라인과 같은 문서 글·순서).
    /// 다 쓰면 다시 열어 불변조건을 확인한다. `--layout` 이면 필드 색인 core-<arm>-<layout>.idx 다
    CoreIndex {
        #[arg(long, value_enum)]
        arm: arms::EngineArm,
        /// 필드 규칙. `single`(기본)은 single 색인 `core-<arm>.idx`, `first-line`·`note` 는 필드 색인
        /// `core-<arm>-<layout>.idx` 다
        #[arg(long, value_enum, default_value_t = Layout::Single)]
        layout: Layout,
        /// 색인 글 규칙. `full`(기본)은 지금 색인 글, `no-title` 은 제목 줄을 뺀 글(A1, `core-<arm>-notitle.idx`,
        /// layout single 만)이다
        #[arg(long, value_enum, default_value_t = engine::Text::Full)]
        text: engine::Text,
        /// 같은 분석기의 single 색인과 문서 블록·위치 블록·문서 길이·id 바이트를 견준다(I-3)
        #[arg(long)]
        compare_single: bool,
        /// 분석 스레드 수(누적·쓰기는 한 스레드)
        #[arg(long, default_value_t = 4)]
        threads: usize,
    },
    /// hapax 엔진(TAAT 전수 BM25, `--delta` 면 BM25+)으로 질의를 돌려 TREC run 과 `<run>.cond.json`(조건과 색인
    /// 헤더 checksum)을 쓴다. 지연은 단일 스레드, 한 바퀴 데운 뒤 잰다
    CoreSearch {
        #[arg(long, value_enum)]
        arm: arms::EngineArm,
        /// 필드 규칙. `single`(기본)은 single 색인 `core-<arm>.idx`, `first-line`·`note` 는 필드 색인
        /// `core-<arm>-<layout>.idx` 다
        #[arg(long, value_enum, default_value_t = Layout::Single)]
        layout: Layout,
        /// 색인 글 규칙. `full`(기본)은 지금 색인 글, `no-title` 은 제목 줄을 뺀 글(A1, `core-<arm>-notitle.idx`,
        /// layout single 만)이다
        #[arg(long, value_enum, default_value_t = engine::Text::Full)]
        text: engine::Text,
        #[arg(long, value_enum)]
        split: Split,
        #[arg(long)]
        k1: f64,
        /// BM25(+) 의 b(BM25F 면 빼고 --field-b·--field-w)
        #[arg(long)]
        b: Option<f64>,
        /// BM25F 의 필드별 b(쉼표 목록, 필드 번호 순 — first-line 은 title,body, note 는 title,heading,body).
        /// --field-w 와 같이 주면 BM25F(--delta 면 BM25F+)이고 --b 는 주지 않는다
        #[arg(long)]
        field_b: Option<String>,
        /// BM25F 의 필드별 w(쉼표 목록, 필드 번호 순, 1e-6 이상 1e6 이하)
        #[arg(long)]
        field_w: Option<String>,
        /// BM25+ 의 δ(유한한 0 이상). 주면 단어가 있는 문서의 단어 몫마다 c_t·idf·δ 를 더하고, run 이름·tag 에
        /// `-delta_<δ>` 를 붙인다. 빼면 BM25 그대로다(이름·내용이 그 전과 같다)
        #[arg(long)]
        delta: Option<f64>,
        /// 질의당 결과 수(1 이상)
        #[arg(long, default_value_t = 100)]
        k: usize,
        /// run 파일(기본: $CACHE/runs/miracl-ko-<split>-core-<arm>-k1_<k1>-b_<b>[-delta_<δ>][-tlen].run)
        #[arg(long)]
        out: Option<PathBuf>,
        /// 실험: 채점 길이를 tantivy 처럼 1바이트로 양자화한다(구현 차이를 떼어 재는 용도)
        #[arg(long)]
        tantivy_lengths: bool,
        /// 질의별 지연(ms, 데운 뒤 둘째 바퀴)을 이 파일에 쓴다(qid 탭 ms). `core-fuse --latencies` 가 읽는다
        #[arg(long)]
        latencies: Option<PathBuf>,
        /// 검색 전략. 결과(run 바이트)는 전략과 상관없이 같다. `exhaustive`(기본)가 아니면 기본 run 파일 이름에
        /// `-s_<전략>` 을 붙이고 조건 파일·출력에 `strategy` 를 적는다
        #[arg(long, value_enum, default_value_t = prune_check::StrategyArg::Exhaustive)]
        strategy: prune_check::StrategyArg,
        /// `--strategy auto` 의 문턱 T: 질의의 Σdf 가 이보다 작으면 전수로 답한다
        #[arg(long, default_value_t = 0)]
        auto_min_postings: u64,
    },
    /// 엔진 top-k 와 oracle(토큰 열에서 바로 센 전수 채점) top-k 가 (docid, 점수 비트)까지 같은지 본다.
    /// 다르면 첫 어긋남을 보이고 실패한다
    CoreOracleCheck {
        #[arg(long, value_enum)]
        arm: arms::EngineArm,
        /// 필드 규칙. `single`(기본)은 single 색인 `core-<arm>.idx`, `first-line`·`note` 는 필드 색인
        /// `core-<arm>-<layout>.idx` 다
        #[arg(long, value_enum, default_value_t = Layout::Single)]
        layout: Layout,
        /// 질의 분할(여러 번 주면 차례로 잇는다)
        #[arg(long = "split", value_enum, default_values_t = [Split::Train])]
        splits: Vec<Split>,
        /// 앞에서부터 이만큼의 질의(0 이면 전부)
        #[arg(long, default_value_t = 1000)]
        queries: usize,
        #[arg(long, default_value_t = 100)]
        k: usize,
        /// BM25 k1. 여러 번 주면 --b 와 순서대로 짝을 지어 차례로 본다. --k1·--b 를 둘 다 빼면 (1.2, 0.75) 하나다.
        /// 하나만 주거나 개수가 다르면 오류다.
        #[arg(long = "k1")]
        k1: Vec<f64>,
        /// BM25 b(--k1 과 짝)
        #[arg(long = "b")]
        b: Vec<f64>,
        /// BM25F 의 필드별 b(쉼표 목록, 필드 번호 순). 여러 번 주면 --k1·--field-w 와 순서대로 짝짓는다. 주면 모든 점검이
        /// BM25F(--delta 면 BM25F+)이고 --b 는 주지 않는다
        #[arg(long = "field-b")]
        field_b: Vec<String>,
        /// BM25F 의 필드별 w(쉼표 목록, 필드 번호 순, --field-b 와 짝)
        #[arg(long = "field-w")]
        field_w: Vec<String>,
        /// BM25+ 의 δ(유한한 0 이상). 주면 모든 (k1, b) 를 그 δ 의 BM25+ 로 대조한다. 빼면 BM25 다
        #[arg(long)]
        delta: Option<f64>,
        /// 분석·oracle 채점 스레드 수
        #[arg(long, default_value_t = 4)]
        threads: usize,
        /// 엔진의 검색 전략(oracle 은 늘 전수)
        #[arg(long, value_enum, default_value_t = prune_check::StrategyArg::Exhaustive)]
        strategy: prune_check::StrategyArg,
        /// `--strategy auto` 의 문턱 T
        #[arg(long, default_value_t = 0)]
        auto_min_postings: u64,
    },
    /// 같은 색인에서 전수 top-k 와 가지치기 전략 top-k 가 질의마다 (docid, 순위, 점수 비트)까지 같은지 본다.
    /// 조합(채점 × k)마다 불일치·길·상한 감시 위반(`hapax-core/bound-audit` 빌드)·셈(`hapax-core/counters` 빌드)을
    /// JSON 으로 내고, 불일치나 위반이 하나라도 있으면 실패한다
    CorePruneCheck {
        #[arg(long, value_enum)]
        arm: arms::EngineArm,
        /// 필드 규칙(기본 `single`)
        #[arg(long, value_enum, default_value_t = Layout::Single)]
        layout: Layout,
        /// 질의 분할(여러 번 주면 차례로 잇는다)
        #[arg(long = "split", value_enum, default_values_t = [Split::Train])]
        splits: Vec<Split>,
        /// 질의당 결과 수(여러 번 준다, 1 이상)
        #[arg(long = "k", required = true)]
        ks: Vec<usize>,
        /// 채점 묶음: `registered` 는 등록한 다섯, `default` 는 BM25 (0.9, 0.4)
        #[arg(long, value_enum, default_value_t = prune_check::ScorerSet::Registered)]
        scorers: prune_check::ScorerSet,
        /// 견줄 전략(전수와 견준다)
        #[arg(long, value_enum, default_value_t = prune_check::StrategyArg::Maxscore)]
        strategy: prune_check::StrategyArg,
        /// `--strategy auto` 의 문턱 T
        #[arg(long, default_value_t = 0)]
        auto_min_postings: u64,
        /// 앞에서부터 이만큼의 질의(0 이면 전부)
        #[arg(long, default_value_t = 0)]
        queries: usize,
    },
    /// 글을 팔의 분석기로 돌려 색인 단어를 한 줄에 하나씩 보인다(디버깅용)
    Analyze {
        #[arg(long, value_enum)]
        arm: Arm,
        /// M 팔에서 구두점·기호로 시작하는 토큰을 남긴다
        #[arg(long)]
        keep_punct: bool,
        /// 분석할 글(여러 개면 줄마다 따로)
        #[arg(required = true)]
        text: Vec<String>,
    },
    /// 분석기만 돌려 질의당 단어 수를 본다(색인 불필요)
    QueryStats {
        #[arg(long, value_enum)]
        split: Split,
    },
    /// 세션 기록(Claude Code jsonl)에서 말뭉치를 검색한 호출을 뽑는다 — 실제 정보 요구의 씨앗
    Seeds {
        /// 세션 기록 폴더(프로젝트 폴더들의 부모)
        #[arg(long)]
        sessions: PathBuf,
        /// 말뭉치를 가리키는 경로 조각(검색 명령·Read 경로에서 찾는다)
        #[arg(long)]
        root: String,
        /// `hapax search … --corpus <이름>` 도 씨앗으로 뽑는다(`--corpus` 값이 이 이름과 같을 때만). 뒤에 연 노트는
        /// `--root` 조각으로 가린다
        #[arg(long)]
        hapax_corpus: Option<String>,
        /// 프로젝트 폴더 이름에 이 조각이 있는 것만 쓴다(여러 번, 생략하면 전부, `=이름` 은 정확히 일치)
        #[arg(long = "project")]
        projects: Vec<String>,
        /// 프로젝트 폴더 이름에 이 조각이 있으면 건너뛴다(여러 번 줄 수 있다)
        #[arg(long = "exclude-project")]
        exclude_projects: Vec<String>,
        /// 말뭉치 설정. 주면 그 제외 규칙(폴더·단어)으로 씨앗도 거른다
        #[arg(long)]
        corpus: Option<PathBuf>,
        /// 검색 뒤 몇 번의 도구 호출 안에서 연 파일을 모을지
        #[arg(long, default_value_t = 30)]
        lookahead: usize,
        /// JSONL 출력(비공개)
        #[arg(long)]
        out: PathBuf,
    },
    /// 노트 말뭉치(설정 JSON)를 읽어 사본 하나로 얼린다 → $CACHE/notes/<이름>/snapshot.jsonl.
    /// 색인·검색·판정 풀은 이 사본만 읽는다
    NotesSnapshot {
        #[arg(long)]
        corpus: PathBuf,
    },
    /// 얼린 노트 사본을 기준선으로 색인한다 → $CACHE/notes/<이름>/index-<팔>/
    NotesIndex {
        #[arg(long)]
        corpus: PathBuf,
        #[arg(long, value_enum)]
        arm: Arm,
        #[arg(long, default_value_t = 4)]
        threads: usize,
    },
    /// 노트 말뭉치 색인으로 질의 TSV(qid 탭 질의)를 돌려 TREC run 을 쓴다
    NotesSearch {
        #[arg(long)]
        corpus: PathBuf,
        #[arg(long, value_enum)]
        arm: Arm,
        #[arg(long)]
        topics: PathBuf,
        #[arg(long, default_value_t = 100)]
        k: usize,
        /// run 출력(비공개)
        #[arg(long)]
        out: PathBuf,
    },
    /// 얼린 노트 사본을 파일 트리로 푼다 → <out>/tree/ 와 <out>/export.json(사본·트리 지문).
    /// 에이전트 과제의 작업 폴더다. 본문 앞 제목 줄을 떼고, 비밀처럼 보여 버린 줄은 사본처럼 없다
    NotesExport {
        #[arg(long)]
        corpus: PathBuf,
        /// 출력 폴더(비공개). 에이전트 작업 폴더로 쓰려면 git 저장소 밖에 둔다
        #[arg(long)]
        out: PathBuf,
    },
    /// 질의 TSV(qid 탭 질의)를 한 arm 의 분석기(hapax-core — 색인·검색과 같은 것)로 나눈 토큰 열을
    /// `qid<TAB>토큰 공백 구분` 으로 쓴다. 캐시·사본은 필요 없다. 두 arm 을 견주려면 두 번 돌린다.
    /// 엔진 팔 넷(ws·m·g·m-mixed)을 받는다. m-mixed 는 원형을 그 첫 조각 바로 앞에 쓴다(둘이 같은 위치라는
    /// 정보는 이 형식에 없다)
    NotesAnalyze {
        #[arg(long, value_enum)]
        arm: arms::EngineArm,
        #[arg(long)]
        topics: PathBuf,
        /// 출력 TSV(비공개)
        #[arg(long)]
        out: PathBuf,
    },
    /// 노트 색인을 한 번 검색해 읽는 글로 낸다(순위·경로·점수와 질의 단어가 든 줄 2개).
    /// 에이전트 A/B 의 `vault-search` 가 같은 출력을 낸다
    NotesQuery {
        #[arg(long)]
        corpus: PathBuf,
        #[arg(long, value_enum, default_value = "ws")]
        arm: Arm,
        #[arg(short, long, default_value_t = 10)]
        k: usize,
        /// 검색어
        #[arg(required = true)]
        query: Vec<String>,
    },
    /// 판정 풀(run 들의 상위 depth 합집합 + 추가 문서, 질의마다 섞음)과 질의별 판정 묶음을 만든다
    Pool {
        #[arg(long)]
        corpus: PathBuf,
        #[arg(long)]
        topics: PathBuf,
        #[arg(long = "run", required = true)]
        runs: Vec<PathBuf>,
        #[arg(long, default_value_t = 10)]
        depth: usize,
        /// 더 넣을 문서 TSV(qid 탭 말뭉치 루트 기준 경로 또는 docid). `hapax-eval disagree` 의 출력(qid 탭 docid)도
        /// 받는다. `--depth 0` 과 함께 주면 이 문서만 든 묶음을 만든다
        #[arg(long)]
        extra: Option<PathBuf>,
        /// 판정자에게 보일 정보 요구 TSV(qid 탭 설명)
        #[arg(long)]
        needs: Option<PathBuf>,
        /// 이 길이(문자)까지는 본문을 다 보인다. 더 길면 앞부분과 뒤쪽 발췌(질의 낱말 주변)를 보인다
        #[arg(long, default_value_t = 20_000)]
        max_chars: usize,
        /// 긴 본문의 발췌 규칙. v2 는 낱말마다 첫 자리를 먼저 보인다. v1 은 파일럿 공식 묶음을 다시 만들 때만 쓴다
        #[arg(long, value_enum, default_value_t = pool::Excerpt::V2)]
        excerpt: pool::Excerpt,
        #[arg(long, default_value_t = 20_261_208)]
        seed: u64,
        /// 질의 하나의 묶음이 이 길이(문자)를 넘으면 그 질의의 쌍을 묶음 순서대로 연속 조각으로 나눠
        /// `<qid>.part-01.md` … 로 쓴다(판정은 조각마다 한 번 부른다). 0 이면 나누지 않는다
        #[arg(long, default_value_t = 0)]
        max_packet_chars: usize,
        /// 같은 조건이어야 하는 앞 묶음 폴더(셋째 판정 묶음이면 처음 묶음). 그 pool.json 과 사본·--seed·
        /// --max-chars·--excerpt·--max-packet-chars·질의 파일·정보 요구 파일(sha256) 가운데 하나라도 다르면
        /// 멈춘다. 그 묶음의 pool.json·pool.tsv sha256 을 이 묶음 pool.json 의 `like` 에 남긴다
        #[arg(long)]
        like: Option<PathBuf>,
        /// 출력 폴더(비공개): pool.tsv 와 질의별 <qid>.md
        #[arg(long)]
        out_dir: PathBuf,
    },
    /// 판정 묶음마다 새 맥락의 `claude -p`(도구·MCP 없음, 환경은 허용 목록만)로 0/1/2 판정을 받아 qrels 로 쓴다.
    /// 이미 판정한 질의는 건너뛰어 끊긴 판정을 이어 간다
    Judge {
        /// `pool` 의 출력 폴더(pool.tsv 와 <qid>.md)
        #[arg(long)]
        packets: PathBuf,
        /// claude 모델 이름(예: opus, fable, sonnet)
        #[arg(long)]
        model: String,
        /// 출력 폴더(비공개): <qid>.qrels·<qid>.reasons.tsv·<qid>.json·all.qrels·summary.json
        #[arg(long)]
        out: PathBuf,
        /// 이 질의만 판정한다(여러 번 줄 수 있다. 생략하면 전부)
        #[arg(long = "qid")]
        qids: Vec<String>,
        /// 호출 실패나 풀과 다른 답이 나오면 몇 번까지 부를지
        #[arg(long, default_value_t = 2)]
        attempts: usize,
        /// claude 실행 파일(`/` 가 들어 있으면 지금 폴더 기준 경로)
        #[arg(long, default_value = "claude")]
        claude: String,
    },
    /// 에이전트 과제 A/B 를 돌린다(a: Read·Grep·Glob, b-mcp: + `hapax mcp` 검색 도구, b-bash: + Bash `vault-search`).
    /// (과제, 반복, 조건)을 고정 시드로 섞고, 실행마다 원래 stream-json·stderr·조건을 남긴다. 끊기면 같은 명령으로 이어
    /// 간다. 멈춤 신호로 멈추면 종료 코드는 128 + 신호 번호다(SIGINT 130·SIGTERM 143)
    AbRun {
        /// `notes-export` 출력 폴더(tree/ 와 export.json). git 저장소 밖이어야 한다
        #[arg(long)]
        export: PathBuf,
        /// 말뭉치 설정. b-bash 의 검색 색인을 찾고, 내보낸 트리와 같은 사본인지 확인한다(b-bash 에는 꼭 준다)
        #[arg(long)]
        corpus: Option<PathBuf>,
        /// 과제 TSV(과제 id 탭 정보 요구 — 평가셋의 needs.tsv). 프롬프트에는 정보 요구가 들어간다
        #[arg(long)]
        tasks: PathBuf,
        /// 질의 TSV(평가셋의 topics.tsv). 주면 과제 id 가 같고, 정보 요구가 질의 글과 다른지 본다(질의를 프롬프트로
        /// 잘못 넣지 않게)
        #[arg(long)]
        topics: Option<PathBuf>,
        /// 나눔 TSV(qid 탭 나눔 …, 평가셋의 split.tsv). `--part` 와 같이 준다
        #[arg(long)]
        split: Option<PathBuf>,
        /// 이 나눔의 과제만 돌린다(여러 번, 예: dev)
        #[arg(long = "part")]
        parts: Vec<String>,
        /// 이 과제만 돌린다(여러 번 줄 수 있다)
        #[arg(long = "qid")]
        qids: Vec<String>,
        #[arg(long, default_value_t = 3)]
        reps: usize,
        /// 돌릴 조건(여러 번, 생략하면 a·b-mcp). b-mcp-k10 은 b-mcp 에 서버 hit 수 상한 10 을 건 것이다
        #[arg(long = "arm", value_enum)]
        arms: Vec<ab::Tools>,
        #[arg(long, default_value_t = 20_261_209)]
        seed: u64,
        /// 에이전트 모델(별칭). 모델마다 다른 --out 으로 돌린다(실제 모델 ID 는 init·결과 줄에서 기록한다)
        #[arg(long, value_parser = ["haiku", "sonnet", "opus"])]
        model: String,
        /// 실행 하나의 제한 시간(초). 넘기면 그 실행은 실패로 센다
        #[arg(long, default_value_t = 600)]
        timeout_secs: u64,
        /// 동시에 돌릴 실행 수
        #[arg(long, default_value_t = 1)]
        jobs: usize,
        /// 실행 하나의 총 시도 수(응답 없음·서버 오류 등 결과 없는 시도 포함. 2 면 다시 한 번 돈다)
        #[arg(long, default_value_t = 2)]
        attempts: usize,
        #[arg(long, default_value = "claude")]
        claude: String,
        /// MCP 조건 서버로 쓸 `hapax` 실행 파일(기본: 이 실행 파일과 같은 폴더의 `hapax`). 출력 폴더 bin/hapax 로 복사한다
        #[arg(long)]
        hapax: Option<PathBuf>,
        /// MCP 조건 서버의 팔(기본: CLI 기본값 m-mixed)
        #[arg(long, value_enum, default_value_t = CliArm::DEFAULT)]
        hapax_arm: CliArm,
        /// 출력 폴더(비공개)
        #[arg(long)]
        out: PathBuf,
    },
    /// A/B 실행 기록에 점수를 매긴다 → runs.tsv, <지표>.<조건>.tsv(과제별 반복 평균), queries.tsv, summary.json.
    /// ANSWER 경로가 판정 풀 밖이면 unjudged.tsv 에 적고 지표 파일은 쓰지 않는다. 모델마다(`ab-run --out` 마다) 따로 매긴다
    AbScore {
        /// `ab-run` 출력 폴더
        #[arg(long)]
        runs: PathBuf,
        /// `notes-export` 출력 폴더
        #[arg(long)]
        export: PathBuf,
        /// 판정 qrels(여러 번 — 개발·잠금 판정, 풀 밖 쌍을 따로 판정한 것을 합친다. 같은 쌍이 두 파일에 있으면 오류다)
        #[arg(long = "qrels", required = true)]
        qrels: Vec<PathBuf>,
        /// `ab-run` 에 준 과제 TSV. 과제 × 반복 × 두 조건이 다 차야 지표 파일을 쓴다
        #[arg(long)]
        tasks: PathBuf,
        /// `ab-run` 과 같은 나눔 TSV·나눔(계획을 같게 고른다)
        #[arg(long)]
        split: Option<PathBuf>,
        #[arg(long = "part")]
        parts: Vec<String>,
        /// 이 과제만 계획으로 본다(`ab-run --qid` 와 같게, 여러 번 줄 수 있다)
        #[arg(long = "qid")]
        qids: Vec<String>,
        #[arg(long, default_value_t = 3)]
        reps: usize,
        /// 견줄 조건 둘(생략하면 a·b-mcp. 이름 글자순으로 앞이 기준이다. 파일럿을 다시 매기려면 --arm a --arm b-bash,
        /// 결과 크기 팔은 --arm b-mcp --arm b-mcp-k10)
        #[arg(long = "arm", value_enum)]
        arms: Vec<ab::Tools>,
        /// 폴더에 실행이 있어도 이 채점에서는 읽지 않을 조건(여러 번). 세 조건을 한 폴더에서 돌리고 쌍마다 채점할
        /// 때 셋째 조건을 준다. 계획 밖 조건으로 세지 않고 summary 의 skipped_arm_runs 에 수를 적는다
        #[arg(long = "skip-arm", value_enum)]
        skip_arms: Vec<ab::Tools>,
        /// 계획이 다 차지 않아도 지표 파일을 쓴다(중간 점검용)
        #[arg(long)]
        allow_partial: bool,
        /// 출력 폴더(비공개)
        #[arg(long)]
        out: PathBuf,
    },
    /// `hapax` CLI 를 새 프로세스로 띄워 재색인 시간·1회 왕복 지연(단계별 p50·p95)·auto 재색인 왕복을 잰다.
    /// 화면에는 집계만 낸다. 말뭉치 설정·캐시는 `hapax` 의 규칙을 따른다
    CliLatency {
        /// `hapax` 바이너리
        #[arg(long)]
        bin: PathBuf,
        /// 말뭉치 이름
        #[arg(long)]
        corpus: String,
        #[arg(long, value_enum)]
        arm: CliArm,
        /// 질의 TSV(qid \t 질의)
        #[arg(long)]
        topics: PathBuf,
        /// 재지 않고 먼저 한 바퀴 도는 횟수(페이지 캐시 데우기)
        #[arg(long, default_value_t = 1)]
        warmup: usize,
        /// 질의 전체를 재는 바퀴 수
        #[arg(long, default_value_t = 3)]
        passes: usize,
        /// `hapax index` 를 돌리는 횟수
        #[arg(long, default_value_t = 3)]
        index_runs: usize,
        /// manifest 의 후보 하나를 낡게 하고 auto 로 검색하는 횟수(edit·touch 각각)
        #[arg(long, default_value_t = 1)]
        refresh_trials: usize,
        #[arg(long, default_value_t = 4)]
        threads: usize,
        /// 표본 원자료 JSONL(비공개 위치)
        #[arg(long)]
        raw: Option<PathBuf>,
    },
    /// 말뭉치 **사본**을 실제로 고치며(수정·추가·삭제) `hapax` auto 왕복과 재색인 단계를 재고, 매번 `hapax index
    /// --full` 과 바이트가 같은지 본다. 루트에 표지 파일 `.hapax-incr-copy` 가 없으면 거부한다. 화면에는 집계만 낸다
    CliIncremental {
        /// `hapax` 바이너리
        #[arg(long)]
        bin: PathBuf,
        /// 사본 말뭉치 이름(설정의 root 가 `--root` 여야 한다 — 다르면 거부한다)
        #[arg(long)]
        corpus: String,
        /// 사본 루트. 표지 파일 `.hapax-incr-copy` 의 내용이 이 경로(canonicalize)여야 한다
        #[arg(long)]
        root: PathBuf,
        /// 잴 arm(여러 번)
        #[arg(long = "arm", value_enum, default_values_t = [CliArm::Ws, CliArm::M, CliArm::MMixed])]
        arms: Vec<CliArm>,
        /// 편집 종류(여러 번): modify-<n>·add·delete
        #[arg(long = "edit", default_values_t = ["modify-1".to_owned(), "add".to_owned(),
              "delete".to_owned(), "modify-10".to_owned(), "modify-100".to_owned()])]
        edits: Vec<String>,
        /// 편집마다 반복 수
        #[arg(long, default_value_t = 5)]
        trials: usize,
        /// 파일 하나를 고친 뒤 `hapax index`(병합)·`--full` 의 최대 RSS 를 재는 횟수(arm 마다)
        #[arg(long, default_value_t = 2)]
        rss_runs: usize,
        /// 검색 질의(결과에는 쓰지 않는다). `--topics` 가 없을 때 모든 회차가 이 질의 하나를 쓴다
        #[arg(long, default_value = "hapax")]
        query: String,
        /// 질의 TSV(qid, 질의). 주면 `--query` 대신 회차 t 가 t 번째 질의(질의 수로 나눈 나머지)를 쓴다
        #[arg(long, conflicts_with = "query")]
        topics: Option<PathBuf>,
        /// 표본 원자료 JSONL(비공개 위치). 질의 글은 쓰지 않고 qid 만 쓴다
        #[arg(long)]
        raw: Option<PathBuf>,
        #[arg(long, default_value_t = 1)]
        seed: u64,
    },
    /// hapax 엔진 팔의 (k1, b) 를 격자로 고른다: 격자 점마다 분할의 모든 질의를 돌려 nDCG@10(목적)·Recall@20·
    /// Recall@100·MRR@10 을 낸다. 동점이면 (0.9, 0.4) 에 가까운 점이다. run 은 쓰지 않는다
    CoreTune {
        #[arg(long, value_enum)]
        arm: arms::EngineArm,
        #[arg(long, value_enum, default_value_t = Split::Train)]
        split: Split,
        /// 격자의 k1(여러 번, 생략하면 0.6·0.9·1.2·1.5)
        #[arg(long = "k1")]
        k1: Vec<f64>,
        /// 격자의 b(여러 번, 생략하면 0.3·0.4·0.5·0.6·0.75)
        #[arg(long = "b")]
        b: Vec<f64>,
        /// 질의당 결과 수
        #[arg(long, default_value_t = 100)]
        k: usize,
        /// 격자 점을 나눠 도는 스레드 수
        #[arg(long, default_value_t = 4)]
        threads: usize,
    },
    /// W4 단계 조정(결정 028): `--tune bm25f` 는 first-line 색인에서 S1(w_title) → S2(b_title) → S3(k1 × b_body) →
    /// S4(S1 선택의 이웃), `bm25`·`bm25-plus`(δ 1)는 single 색인에서 S3 만 돈다. 출발점은 고정 θ(k1 0.9, b 0.4, w 1),
    /// 목적은 nDCG@10, 동점 폭 0.005(출발점에 가까운 점, 그다음 작은 값). 단계별 격자 전체를 JSON 으로 낸다
    CoreStageTune {
        #[arg(long, value_enum)]
        arm: arms::EngineArm,
        #[arg(long, value_enum)]
        tune: tune::Family,
        /// 조정 분할. train 만 받는다(dev 는 비교용이라 거부한다)
        #[arg(long, value_enum, default_value_t = Split::Train)]
        split: Split,
        #[arg(long, default_value_t = 100)]
        k: usize,
        /// 격자 점을 나눠 도는 스레드 수(결과는 스레드 수와 상관없다)
        #[arg(long, default_value_t = 4)]
        threads: usize,
    },
    /// 노트 사본에서 W4 단계 조정을 돈다(`--tune bm25f` 는 note 색인, title·heading 두 필드). 질의 파일의 qid 가 모두
    /// 나눔 파일의 dev 여야 한다 — 잠금 등 다른 나눔의 qid 나 나눔 파일에 없는 qid 가 하나라도 있으면 아무것도
    /// 돌리기 전에 멈춘다. qrels 는 질의 파일의 qid 줄만 쓴다. 출력은 집계(격자 점의 평균 지표, judged@10 포함)뿐이다
    NotesCoreTune {
        #[arg(long)]
        corpus: PathBuf,
        #[arg(long, value_enum)]
        arm: arms::EngineArm,
        #[arg(long, value_enum)]
        tune: tune::Family,
        /// 질의 TSV(qid 탭 질의)
        #[arg(long)]
        topics: PathBuf,
        /// 판정(TREC qrels). 판정 없는 문서는 0 으로 센다
        #[arg(long)]
        qrels: PathBuf,
        /// 나눔 TSV(qid 탭 나눔 …, 평가셋의 split.tsv). 조정 나눔은 dev 로 고정이다(인자로 열지 않는다)
        #[arg(long)]
        split: PathBuf,
        #[arg(long, default_value_t = 100)]
        k: usize,
        #[arg(long, default_value_t = 4)]
        threads: usize,
    },
    /// MIRACL run 들을 RRF(Σ 1/(k + rank), 팔별 상위 depth)로 합쳐 run 을 쓴다. 동점은 docid 오름차순이다.
    /// `--latencies` 를 run 마다 주면 질의마다 (구성 팔 지연의 합 + 합치는 시간)의 분위수를 낸다
    CoreFuse {
        #[arg(long = "run", required = true)]
        runs: Vec<PathBuf>,
        /// `core-search --latencies` 출력(run 과 같은 순서로 하나씩)
        #[arg(long = "latencies")]
        latencies: Vec<PathBuf>,
        #[arg(long, default_value_t = hapax_core::fusion::RRF_K)]
        rrf_k: u32,
        #[arg(long, default_value_t = hapax_core::fusion::RRF_DEPTH)]
        depth: usize,
        /// 질의당 낼 결과 수
        #[arg(long, default_value_t = 100)]
        k: usize,
        /// 질의(qid) 집합이 다른 run 도 합친다. 결과가 없는 질의는 run 에 줄이 없다(MIRACL ws: dev 1·train 7 질의)
        #[arg(long)]
        allow_ragged: bool,
        #[arg(long)]
        out: PathBuf,
    },
    /// 얼린 노트 사본을 hapax 엔진으로 색인한다 → $CACHE/notes/<이름>/core-<팔>.idx(말뭉치 fingerprint = 사본 sha256)
    NotesCoreIndex {
        #[arg(long)]
        corpus: PathBuf,
        #[arg(long, value_enum)]
        arm: arms::EngineArm,
        /// 필드 규칙. `single`(기본)은 single 색인 `core-<arm>.idx`, `first-line`·`note` 는 필드 색인
        /// `core-<arm>-<layout>.idx` 다
        #[arg(long, value_enum, default_value_t = Layout::Single)]
        layout: Layout,
        /// 색인 글 규칙. `full`(기본)은 지금 색인 글, `no-title` 은 제목 줄을 뺀 글(A1, `core-<arm>-notitle.idx`,
        /// layout single 만)이다
        #[arg(long, value_enum, default_value_t = engine::Text::Full)]
        text: engine::Text,
        /// 같은 분석기의 single 색인과 문서 블록·위치 블록 바이트를 견준다(I-3, 집계만 낸다)
        #[arg(long)]
        compare_single: bool,
        #[arg(long, default_value_t = 4)]
        threads: usize,
    },
    /// 노트 사본의 hapax 엔진 색인으로 질의 TSV(qid 탭 질의)를 돌려 TREC run 과 `<run>.cond.json`(사본·팔·θ(·δ)·분석
    /// fingerprint·run sha256·질의 파일 sha256·질의 수)을 쓴다. `notes-fuse`·`pool` 이 그 조건으로 짝을 확인한다
    NotesCoreSearch {
        #[arg(long)]
        corpus: PathBuf,
        #[arg(long, value_enum)]
        arm: arms::EngineArm,
        /// 필드 규칙. `single`(기본)은 single 색인 `core-<arm>.idx`, `first-line`·`note` 는 필드 색인
        /// `core-<arm>-<layout>.idx` 다
        #[arg(long, value_enum, default_value_t = Layout::Single)]
        layout: Layout,
        /// 색인 글 규칙. `full`(기본)은 지금 색인 글, `no-title` 은 제목 줄을 뺀 글(A1, `core-<arm>-notitle.idx`,
        /// layout single 만)이다
        #[arg(long, value_enum, default_value_t = engine::Text::Full)]
        text: engine::Text,
        #[arg(long)]
        k1: f64,
        /// BM25(+) 의 b(BM25F 면 빼고 --field-b·--field-w)
        #[arg(long)]
        b: Option<f64>,
        /// BM25F 의 필드별 b(쉼표 목록, 필드 번호 순 — first-line 은 title,body, note 는 title,heading,body).
        /// --field-w 와 같이 주면 BM25F(--delta 면 BM25F+)이고 --b 는 주지 않는다
        #[arg(long)]
        field_b: Option<String>,
        /// BM25F 의 필드별 w(쉼표 목록, 필드 번호 순, 1e-6 이상 1e6 이하)
        #[arg(long)]
        field_w: Option<String>,
        /// BM25+ 의 δ(유한한 0 이상). 주면 variant·tag 에 `-delta_<δ>` 를 붙이고 조건 파일에 `scorer`·`delta` 를
        /// 적는다. 빼면 BM25 그대로다(이름·조건 파일이 그 전과 같다)
        #[arg(long)]
        delta: Option<f64>,
        #[arg(long)]
        topics: PathBuf,
        #[arg(long, default_value_t = 100)]
        k: usize,
        /// run 출력(비공개)
        #[arg(long)]
        out: PathBuf,
    },
    /// 같은 노트 사본에서 나온 `notes-core-search` run 들을 RRF 로 합쳐 run 과 조건 파일(구성 run 의 sha256·조건)을
    /// 쓴다. 구성 run 의 바이트·tag·깊이(k ≥ depth)·질의 파일이 조건 파일과 어긋나면 멈춘다
    NotesFuse {
        #[arg(long)]
        corpus: PathBuf,
        #[arg(long = "run", required = true)]
        runs: Vec<PathBuf>,
        #[arg(long, default_value_t = hapax_core::fusion::RRF_K)]
        rrf_k: u32,
        #[arg(long, default_value_t = hapax_core::fusion::RRF_DEPTH)]
        depth: usize,
        #[arg(long, default_value_t = 100)]
        k: usize,
        /// 다른 질의 파일(sha256·질의 수)로 만든 run 도 합친다. 그렇게 합친 run 은 `pool` 에 넣지 못한다(질의 파일 대조)
        #[arg(long)]
        allow_ragged: bool,
        /// run 출력(비공개)
        #[arg(long)]
        out: PathBuf,
    },
    /// 얼린 노트 사본의 필드 통계(`hapax_core::fields`): 문서 길이, layout·필드별 보유·길이·토큰 비중, 필드 블록 항목
    /// 수, I-9 불일치 수, 줄 단위 분석 시간. 집계만 표준 출력에 낸다(문서별 값·제목·경로·단어는 내지 않는다)
    NotesFieldStats {
        #[arg(long)]
        corpus: PathBuf,
        #[command(flatten)]
        args: field_stats::Args,
    },
    /// MIRACL 말뭉치의 필드 통계(`notes-field-stats` 와 같은 집계)
    FieldStats {
        #[command(flatten)]
        args: field_stats::Args,
        /// N 개에 하나(0번부터)만 본다
        #[arg(long, default_value_t = 1)]
        every: usize,
    },
    /// MIRACL 질의를 hapax 엔진 팔의 분석기로 분석해 `qid<탭>단어 …` 로 쓴다(색인 불필요). 팔끼리 질의 분석이
    /// 갈리는 질의를 골라 지표 차이를 나눠 볼 때 쓴다
    CoreQueryTerms {
        #[arg(long, value_enum)]
        arm: arms::EngineArm,
        #[arg(long, value_enum)]
        split: Split,
        #[arg(long)]
        out: PathBuf,
    },
}

/// 노트 색인을 한 번 검색해 [`query::render`] 의 글을 낸다. `expect_snapshot` 이 있으면 사본 지문이 그것과
/// 같을 때만 검색한다(에이전트 A/B 가 실험 중에 바뀐 사본을 검색하지 않게).
fn notes_query(
    cache: &Path,
    config: &notes::CorpusConfig,
    arm: Arm,
    k: usize,
    query: &str,
    expect_snapshot: Option<&str>,
) -> Result<String> {
    ensure!(
        (1..=query::MAX_K).contains(&k),
        "k 는 1 이상 {} 이하다",
        query::MAX_K
    );
    let base = notes_dir(cache, config);
    let snapshot = notes::read_snapshot(&base)?;
    if let Some(expected) = expect_snapshot {
        ensure!(
            snapshot.fingerprint == expected,
            "노트 사본({})이 실험을 시작할 때({expected})와 다르다 — 검색하지 않는다",
            snapshot.fingerprint
        );
    }
    let morph = morph_for(arm, false)?;
    let condition = notes_condition(arm, morph.as_ref(), &snapshot.fingerprint)?;
    let topics = vec![("q".to_owned(), query.to_owned())];
    let (mut results, _) = baseline::search(
        &base.join(format!("index-{}", arm.name())),
        arm,
        morph.as_ref(),
        &topics,
        k,
        &condition,
    )?;
    let hits = results.pop().map(|(_, hits)| hits).unwrap_or_default();
    let terms = baseline::query_terms(arm, morph.as_ref(), query)?;
    query::render(&snapshot, &hits, &terms, arm, morph.as_ref())
}

/// `vault-search` 로 불렸을 때: 환경 변수가 가리키는 말뭉치를 검색해 표준 출력에 쓴다.
fn vault_search() -> Result<()> {
    let (query, k) = query::vault_search_args()?;
    let env = query::vault_search_env()?;
    let cache = miracl::cache_root()?;
    let config = notes::CorpusConfig::from_path(&env.corpus)?;
    print!(
        "{}",
        notes_query(&cache, &config, env.arm, k, &query, env.snapshot.as_deref())?
    );
    Ok(())
}

/// 경로를 절대 경로로 풀고, 이미 있는 가장 가까운 조상을 `canonicalize` 한다(심볼릭 링크·`..` 해소).
/// 아직 없는 꼬리 부분에 `..` 가 있으면 오류다. 끊긴 심볼릭 링크도 "있는" 것으로 쳐서 풀다가 오류가 난다
/// (없는 꼬리로 보면 그 링크를 따라 쓰는 파일이 엉뚱한 곳에 생긴다).
fn resolve_path(path: &Path) -> Result<PathBuf> {
    use std::path::Component;
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let components: Vec<Component<'_>> = absolute.components().collect();
    let mut split = components.len();
    while split > 1
        && fs::symlink_metadata(components[..split].iter().collect::<PathBuf>()).is_err()
    {
        split -= 1;
    }
    let existing: PathBuf = components[..split].iter().collect();
    let mut resolved = fs::canonicalize(&existing).with_context(|| {
        format!(
            "{} 를 풀지 못했다(끊긴 심볼릭 링크일 수 있다)",
            existing.display()
        )
    })?;
    for component in &components[split..] {
        match component {
            Component::Normal(name) => resolved.push(name),
            Component::CurDir => {}
            _ => bail!("{} 의 아직 없는 부분에 `..` 가 있다", path.display()),
        }
    }
    Ok(resolved)
}

/// 비공개 출력(노트 본문·질의·판정·색인)이 git 작업 트리의 공개 경로에 떨어지는 것을 막는다.
///
/// 경로를 [`resolve_path`] 로 풀고, 그 위로 `.git`(폴더나 작업 트리의 파일)이 있는 첫 폴더를 작업 트리 루트로 본다.
/// 작업 트리 안이면 `<루트>/data/private/` 아래만 허용한다(그 폴더는 `.gitignore` 에 있다). 어느 폴더에서 실행하든,
/// `..`·심볼릭 링크를 거치든 같은 판정이다. 실수 방지용이다 — 파일을 다 쓴 뒤의 `git add` 까지 막지는 않는다.
fn ensure_private(path: &Path) -> Result<()> {
    let resolved = resolve_path(path)?;
    let Some(root) = resolved.ancestors().find(|dir| dir.join(".git").exists()) else {
        return Ok(());
    };
    ensure!(
        resolved.starts_with(root.join("data").join("private")),
        "{} 는 git 작업 트리 {} 안의 공개 경로다 — 비공개 출력은 그 저장소의 data/private/ 아래나 저장소 밖에 둔다",
        path.display(),
        root.display()
    );
    Ok(())
}

/// run 옆에 쓰는 조건 파일(`<run>.cond.json`). 쓰는 명령은 `notes-search`(tantivy 기준선)·`notes-core-search`·
/// `notes-fuse`·`core-search`(MIRACL)다.
fn run_condition_path(run: &Path) -> PathBuf {
    let mut name = run.as_os_str().to_owned();
    name.push(".cond.json");
    PathBuf::from(name)
}

/// `--field-b`·`--field-w` 의 쉼표 목록(없으면 빈 목록).
fn optional_list(text: Option<&str>) -> Result<Vec<f64>> {
    text.map_or(Ok(Vec::new()), engine::parse_list)
}

fn notes_dir(cache: &Path, config: &notes::CorpusConfig) -> PathBuf {
    cache.join("notes").join(&config.name)
}

fn variant(arm: Arm, keep_punct: bool) -> String {
    match (arm, keep_punct) {
        (Arm::M, true) => "m-keep-punct".to_owned(),
        _ => arm.name().to_owned(),
    }
}

fn morph_for(arm: Arm, keep_punct: bool) -> Result<Option<Morph>> {
    Ok(match arm {
        Arm::M => Some(Morph::new(!keep_punct)?),
        Arm::Ws => None,
        Arm::G | Arm::MMixed => bail!(
            "tantivy 기준선은 ws·m 만 있다 — {} 는 hapax 엔진 팔이다",
            arm.name()
        ),
    })
}

/// 지금 코드·매니페스트로 계산한 색인 조건.
fn condition(arm: Arm, keep_punct: bool, morph: Option<&Morph>) -> Result<baseline::Condition> {
    Ok(baseline::Condition {
        variant: variant(arm, keep_punct),
        analyzer: baseline::analyzer_fingerprint(arm, morph)?,
        corpus: miracl::corpus_fingerprint()?,
    })
}

/// 노트 사본 색인의 조건. 말뭉치 지문은 사본 파일의 sha256 이다.
fn notes_condition(arm: Arm, morph: Option<&Morph>, snapshot: &str) -> Result<baseline::Condition> {
    Ok(baseline::Condition {
        variant: variant(arm, false),
        analyzer: baseline::analyzer_fingerprint(arm, morph)?,
        corpus: format!("notes:{snapshot}"),
    })
}

/// A/B 과제를 고른다: 과제 TSV(qid 탭 정보 요구)에서 `split`·`parts`(나눔 TSV 의 둘째 칸)와 `qids` 로 거른다.
/// `topics` 를 주면 과제 id 가 질의 TSV 와 같고 정보 요구가 질의 글과 다른지 본다.
fn select_tasks(
    tasks: &Path,
    topics: Option<&Path>,
    split: Option<&Path>,
    parts: &[String],
    qids: &[String],
) -> Result<Vec<(String, String)>> {
    let mut tasks = pool::read_unique_pairs(tasks)?;
    if let Some(topics) = topics {
        let topics: BTreeMap<String, String> =
            pool::read_unique_pairs(topics)?.into_iter().collect();
        let task_ids: BTreeSet<&str> = tasks.iter().map(|(q, _)| q.as_str()).collect();
        let topic_ids: BTreeSet<&str> = topics.keys().map(String::as_str).collect();
        ensure!(
            task_ids == topic_ids,
            "과제 TSV 와 질의 TSV 의 과제 id 가 다르다(과제 {}개, 질의 {}개)",
            task_ids.len(),
            topic_ids.len()
        );
        let same: Vec<&str> = tasks
            .iter()
            .filter(|(qid, need)| {
                topics
                    .get(qid)
                    .is_some_and(|query| query.trim() == need.trim())
            })
            .map(|(qid, _)| qid.as_str())
            .collect();
        ensure!(
            same.is_empty(),
            "정보 요구가 질의 글과 같은 과제가 {}개다 — --tasks 에 needs.tsv 를 줬는지 본다",
            same.len()
        );
    }
    ensure!(
        parts.is_empty() || split.is_some(),
        "--part 는 --split 과 같이 준다"
    );
    if let Some(split) = split {
        ensure!(!parts.is_empty(), "--split 은 --part 와 같이 준다");
        let text = fs::read_to_string(split)
            .with_context(|| format!("{} 를 읽지 못했다", split.display()))?;
        let mut part_of = BTreeMap::new();
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            let mut cells = line.split('\t');
            let (Some(qid), Some(part)) = (cells.next(), cells.next()) else {
                bail!("{} 의 줄에 나눔 칸이 없다", split.display());
            };
            part_of.insert(qid.trim().to_owned(), part.trim().to_owned());
        }
        for part in parts {
            ensure!(
                part_of.values().any(|p| p == part),
                "{} 에 나눔 {part:?} 가 없다",
                split.display()
            );
        }
        for (qid, _) in &tasks {
            ensure!(
                part_of.contains_key(qid),
                "과제 {qid} 가 {} 에 없다",
                split.display()
            );
        }
        tasks.retain(|(qid, _)| part_of.get(qid).is_some_and(|p| parts.contains(p)));
    }
    if !qids.is_empty() {
        let known: BTreeSet<&str> = tasks.iter().map(|(q, _)| q.as_str()).collect();
        for qid in qids {
            ensure!(
                known.contains(qid.as_str()),
                "과제 {qid} 가 (고른 나눔에) 없다"
            );
        }
        tasks.retain(|(qid, _)| qids.contains(qid));
    }
    ensure!(!tasks.is_empty(), "고른 과제가 없다");
    Ok(tasks)
}

fn main() -> Result<()> {
    if query::invoked_as_vault_search() {
        return vault_search();
    }
    let cli = Cli::parse();
    let cache = match cli.cache {
        Some(dir) => dir,
        None => miracl::cache_root()?,
    };
    let data = cache.join("miracl-ko");
    match cli.command {
        Command::Fetch => {
            miracl::fetch(&data)?;
            eprintln!("완료: {}", data.display());
        }
        Command::Index {
            arm,
            threads,
            keep_punct,
        } => {
            miracl::verify(&data)?;
            let start = Instant::now();
            let passages = miracl::read_corpus(&data)?;
            eprintln!(
                "말뭉치 {}개 적재 {:.1}s",
                passages.len(),
                start.elapsed().as_secs_f64()
            );
            let morph = morph_for(arm, keep_punct)?;
            let condition = condition(arm, keep_punct, morph.as_ref())?;
            let dir = data.join(format!("index-{}", condition.variant));
            let stats = baseline::build(&dir, arm, &passages, morph.as_ref(), threads, &condition)?;
            println!("{}", serde_json::to_string(&stats)?);
        }
        Command::Search {
            arm,
            split,
            k,
            out,
            keep_punct,
        } => {
            let name = variant(arm, keep_punct);
            let dir = data.join(format!("index-{name}"));
            let topics = miracl::read_topics(&data, split)?;
            let morph = morph_for(arm, keep_punct)?;
            let condition = condition(arm, keep_punct, morph.as_ref())?;
            let (results, stats) =
                baseline::search(&dir, arm, morph.as_ref(), &topics, k, &condition)?;
            let out = out.unwrap_or_else(|| {
                cache
                    .join("runs")
                    .join(format!("miracl-ko-{}-{name}.run", split.name()))
            });
            write_run(&out, &format!("tantivy-{name}"), &results)?;
            eprintln!(
                "run {} — 평가: hapax-eval eval --qrels {} --run {}",
                out.display(),
                miracl::qrels_path(&data, split).display(),
                out.display()
            );
            println!("{}", serde_json::to_string(&stats)?);
        }
        Command::CoreIndex {
            arm,
            layout,
            text,
            compare_single,
            threads,
        } => {
            let stats =
                engine::core_index(&data, arm.arm(), layout, text, threads, compare_single)?;
            println!("{}", serde_json::to_string(&stats)?);
        }
        Command::CoreSearch {
            arm,
            layout,
            text,
            split,
            k1,
            b,
            field_b,
            field_w,
            delta,
            k,
            out,
            tantivy_lengths,
            latencies,
            strategy,
            auto_min_postings,
        } => {
            let args = engine::SearchArgs {
                arm: arm.arm(),
                layout,
                text,
                split,
                k1,
                b,
                field_b: optional_list(field_b.as_deref())?,
                field_w: optional_list(field_w.as_deref())?,
                delta,
                k,
                out,
                tantivy_lengths,
                latencies,
                strategy: strategy.strategy(auto_min_postings),
            };
            let stats = engine::core_search(&cache, &data, &args)?;
            println!("{}", serde_json::to_string(&stats)?);
        }
        Command::CoreOracleCheck {
            arm,
            layout,
            splits,
            queries,
            k,
            k1,
            b,
            field_b,
            field_w,
            delta,
            threads,
            strategy,
            auto_min_postings,
        } => {
            let fields = engine::field_params(&k1, &field_b, &field_w)?;
            ensure!(
                fields.is_empty() || b.is_empty(),
                "BM25F(--field-b·--field-w)에는 --b 를 주지 않는다"
            );
            let params = if fields.is_empty() {
                engine::param_pairs(&k1, &b)?
            } else {
                Vec::new()
            };
            let args = engine::OracleArgs {
                arm: arm.arm(),
                layout,
                fields,
                splits,
                queries,
                k,
                params,
                delta,
                threads,
                strategy: strategy.strategy(auto_min_postings),
            };
            let report = engine::core_oracle_check(&data, &args)?;
            println!("{}", serde_json::to_string(&report)?);
        }
        Command::CorePruneCheck {
            arm,
            layout,
            splits,
            ks,
            scorers,
            strategy,
            auto_min_postings,
            queries,
        } => {
            let args = prune_check::PruneArgs {
                arm: arm.arm(),
                layout,
                splits,
                ks,
                scorers,
                strategy: strategy.strategy(auto_min_postings),
                queries,
            };
            let (report, ok) = prune_check::core_prune_check(&data, &args)?;
            println!("{}", serde_json::to_string(&report)?);
            ensure!(
                ok,
                "가지치기 결과가 전수와 다르거나 상한 감시 위반이 있다(위 JSON 의 mismatches·violations)"
            );
        }
        Command::Analyze {
            arm,
            keep_punct,
            text,
        } => {
            let morph = morph_for(arm, keep_punct)?;
            for line in &text {
                let terms = baseline::query_terms(arm, morph.as_ref(), line)?;
                println!("{line}\t{}", terms.join(" | "));
            }
        }
        Command::QueryStats { split } => {
            let topics = miracl::read_topics(&data, split)?;
            for (arm, keep_punct) in [(Arm::Ws, false), (Arm::M, false), (Arm::M, true)] {
                let morph = morph_for(arm, keep_punct)?;
                let mut total = 0usize;
                let mut empty = 0usize;
                for (_, query) in &topics {
                    let terms = baseline::query_terms(arm, morph.as_ref(), query)?;
                    total += terms.len();
                    empty += usize::from(terms.is_empty());
                }
                println!(
                    "{}\t질의 {}\t평균 단어 {:.2}\t빈 질의 {}",
                    variant(arm, keep_punct),
                    topics.len(),
                    total as f64 / topics.len().max(1) as f64,
                    empty
                );
            }
        }
        Command::Seeds {
            sessions,
            root,
            hapax_corpus,
            projects,
            exclude_projects,
            corpus,
            lookahead,
            out,
        } => {
            ensure_private(&out)?;
            let mut filter = seeds::Filter {
                projects,
                exclude_projects,
                ..Default::default()
            };
            if let Some(corpus) = corpus {
                let config = notes::CorpusConfig::from_path(&corpus)?;
                filter.drop_if_contains = config.exclude_if_contains;
                filter.exclude_dirs = config.exclude_dirs;
            }
            let (seeds, dropped) = seeds::extract(
                &sessions,
                &root,
                hapax_corpus.as_deref(),
                &filter,
                lookahead,
            )?;
            if let Some(parent) = out.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut file = BufWriter::new(File::create(&out)?);
            for seed in &seeds {
                serde_json::to_writer(&mut file, seed)?;
                writeln!(file)?;
            }
            file.flush()?;
            let sessions_with_seeds = seeds
                .iter()
                .map(|s| (&s.project, &s.session))
                .collect::<std::collections::HashSet<_>>()
                .len();
            eprintln!(
                "씨앗 {}개(세션 {}개) → {} · 버림 {}",
                seeds.len(),
                sessions_with_seeds,
                out.display(),
                serde_json::to_string(&dropped)?
            );
        }
        Command::NotesSnapshot { corpus } => {
            let config = notes::CorpusConfig::from_path(&corpus)?;
            let base = notes_dir(&cache, &config);
            ensure_private(&base)?;
            let notes = notes::read(&config)?;
            let fingerprint = notes::write_snapshot(&base, &notes)?;
            println!(
                "{}",
                serde_json::json!({
                    "notes": notes.passages.len(),
                    "excluded_by_dir": notes.excluded_by_dir,
                    "excluded_by_content": notes.excluded_by_content,
                    "redacted_lines": notes.redacted_lines,
                    "skipped_non_utf8": notes.skipped_non_utf8,
                    "skipped_unreadable": notes.skipped_unreadable,
                    "skipped_links": notes.skipped.links,
                    "skipped_unreadable_dirs": notes.skipped.unreadable_dirs,
                    "skipped_non_utf8_names": notes.skipped.non_utf8_names,
                    "snapshot": fingerprint,
                })
            );
        }
        Command::NotesIndex {
            corpus,
            arm,
            threads,
        } => {
            let config = notes::CorpusConfig::from_path(&corpus)?;
            let base = notes_dir(&cache, &config);
            ensure_private(&base)?;
            let snapshot = notes::read_snapshot(&base)?;
            let morph = morph_for(arm, false)?;
            let condition = notes_condition(arm, morph.as_ref(), &snapshot.fingerprint)?;
            let stats = baseline::build(
                &base.join(format!("index-{}", arm.name())),
                arm,
                &snapshot.passages,
                morph.as_ref(),
                threads,
                &condition,
            )?;
            println!("{}", serde_json::to_string(&stats)?);
        }
        Command::NotesSearch {
            corpus,
            arm,
            topics,
            k,
            out,
        } => {
            ensure_private(&out)?;
            let config = notes::CorpusConfig::from_path(&corpus)?;
            let base = notes_dir(&cache, &config);
            let fingerprint = notes::fingerprint(&base.join(notes::SNAPSHOT_FILE))?;
            let topics = pool::read_unique_pairs(&topics)?;
            let morph = morph_for(arm, false)?;
            let condition = notes_condition(arm, morph.as_ref(), &fingerprint)?;
            let (results, stats) = baseline::search(
                &base.join(format!("index-{}", arm.name())),
                arm,
                morph.as_ref(),
                &topics,
                k,
                &condition,
            )?;
            write_run(&out, &format!("tantivy-{}", arm.name()), &results)?;
            // run 이 어느 사본·분석에서 나왔는지 옆에 적는다. pool 이 이걸로 사본과 짝을 확인한다.
            // `index_checksum` 은 넣지 않는다: hapax-core 색인 파일이 아니라 tantivy 색인 폴더라 헤더 checksum 이 없다.
            // 이 색인의 짝은 `condition`(variant·분석·사본) 그 자체다 — `baseline::search` 가 색인 폴더의 meta 와
            // 견주고 다르면 멈춘다.
            fs::write(
                run_condition_path(&out),
                serde_json::to_string_pretty(
                    &serde_json::json!({ "condition": condition, "k": k }),
                )?,
            )?;
            println!("{}", serde_json::to_string(&stats)?);
        }
        Command::NotesExport { corpus, out } => {
            ensure_private(&out)?;
            let config = notes::CorpusConfig::from_path(&corpus)?;
            let snapshot = notes::read_snapshot(&notes_dir(&cache, &config))?;
            let meta = notes::export(&out, &config.name, &snapshot)?;
            println!("{}", serde_json::to_string(&meta)?);
        }
        Command::NotesAnalyze { arm, topics, out } => {
            ensure_private(&out)?;
            let topics = pool::read_unique_pairs(&topics)?;
            let arm = arm.arm();
            let analyzer = hapax_core::analysis::Analyzer::new(arm)?;
            let (text, tokens, empty) = analyze_topics(&analyzer, &topics)?;
            if let Some(parent) = out.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&out, text)?;
            eprintln!(
                "{}: 질의 {} · 토큰 {tokens} · 토큰 없는 질의 {empty} → {}",
                arm.name(),
                topics.len(),
                out.display()
            );
        }
        Command::NotesQuery {
            corpus,
            arm,
            k,
            query,
        } => {
            let config = notes::CorpusConfig::from_path(&corpus)?;
            print!(
                "{}",
                notes_query(&cache, &config, arm, k, &query.join(" "), None)?
            );
        }
        Command::AbRun {
            export,
            corpus,
            tasks,
            topics,
            split,
            parts,
            qids,
            reps,
            arms,
            seed,
            model,
            timeout_secs,
            jobs,
            attempts,
            claude,
            hapax,
            hapax_arm,
            out,
        } => {
            ensure_private(&out)?;
            let export = fs::canonicalize(&export)
                .with_context(|| format!("{} 가 없다", export.display()))?;
            let meta = notes::read_export_meta(&export)?;
            let tree = export.join(notes::EXPORT_TREE);
            let snapshot = match &corpus {
                Some(corpus) => {
                    let config = notes::CorpusConfig::from_path(corpus)?;
                    ensure!(
                        meta.corpus == config.name,
                        "내보낸 트리의 말뭉치 {} 가 설정의 {} 와 다르다",
                        meta.corpus,
                        config.name
                    );
                    let snapshot =
                        notes::fingerprint(&notes_dir(&cache, &config).join(notes::SNAPSHOT_FILE))?;
                    ensure!(
                        meta.snapshot == snapshot,
                        "내보낸 트리의 사본과 지금 사본이 다르다 — 검색 색인과 트리가 어긋난다. 다시 내보내라"
                    );
                    Some(snapshot)
                }
                None => None,
            };
            let tasks = select_tasks(&tasks, topics.as_deref(), split.as_deref(), &parts, &qids)?;
            let mut arms = if arms.is_empty() {
                vec![ab::Tools::A, ab::Tools::BMcp]
            } else {
                arms
            };
            arms.sort();
            arms.dedup();
            let env_pass = ab::inherited_env_to_pass();
            // 준비(검색 도구 복사·색인)도 잠금 아래에서 한다. 두 ab-run 이 같은 폴더를 준비하다 엉키지 않게.
            fs::create_dir_all(&out)?;
            let out = fs::canonicalize(&out)?;
            let lock = ab::OutLock::acquire(&out)?;
            // 여기부터 Ctrl-C·창 닫기는 도는 claude 를 그룹째 끝내고 멈춘다(자식은 따로 프로세스 그룹이다).
            for signal in ab::install_stop_signals()? {
                eprintln!("참고: 신호 {signal} 는 물려받은 무시(SIG_IGN)를 그대로 둔다");
            }
            // 준비(검색 도구·MCP 검색 색인) 중의 Ctrl-C 는 같은 프로세스 그룹의 자식(`hapax index` 등)도 받아 그 자식이
            // 신호로 끝나고 준비가 실패한다. 그 실패는 오류(1)가 아니라 멈춤(128 + 신호)이다(PR #16 리뷰). 준비가
            // 끝난 뒤에 신호가 섰어도 실행으로 넘어가지 않는다.
            let prepared = (|| -> Result<_> {
                let search = if arms.contains(&ab::Tools::BBash) {
                    let corpus = corpus
                        .as_ref()
                        .context("b-bash 조건에는 --corpus 가 필요하다")?;
                    let snapshot = snapshot.as_deref().context("사본 지문이 없다")?;
                    let condition = notes_condition(Arm::Ws, None, snapshot)?;
                    let index = format!(
                        "{}/{}/{}",
                        condition.variant, condition.analyzer, condition.corpus
                    );
                    let setup = ab::prepare_search(&out, corpus, &cache, &index, snapshot)?;
                    let probe = ab::preflight_search(&setup, &env_pass, "노트")?;
                    eprintln!("vault-search 시험 호출 통과({}줄)", probe.lines().count());
                    Some(setup)
                } else {
                    None
                };
                // MCP 조건(b-mcp·b-mcp-k10)마다 서버 하나. 실행 파일·색인은 출력 폴더 하나에서 함께 쓴다.
                let mut mcp = Vec::new();
                for &tools in arms.iter().filter(|tools| tools.uses_mcp()) {
                    let source = match &hapax {
                        Some(path) => resolve_path(path)?,
                        None => std::env::current_exe()
                            .context("지금 실행 파일을 찾지 못했다")?
                            .with_file_name("hapax"),
                    };
                    let mut setup =
                        ab_mcp::prepare(&out, &tree, &source, hapax_arm, tools, &env_pass)?;
                    // 상한 조건은 자르기 확인 결과를 조건 기록에 남긴다(상한 없는 조건은 None 이라 기록이 그대로다).
                    setup.record.cut_check = setup.preflight(&env_pass, "노트")?;
                    let cap = match (&setup.record.max_k, &setup.record.cut_check) {
                        (Some(max_k), Some(check)) if check.tested => format!(
                            ", k 상한 {max_k}: k {} 검색 hit {} → {}",
                            hapax_cli::query::MAX_K,
                            check.uncapped_hits,
                            check.capped_hits
                        ),
                        (Some(max_k), _) => format!(", k 상한 {max_k}: 자르기를 시험하지 못했다"),
                        (None, _) => String::new(),
                    };
                    eprintln!(
                        "hapax mcp 시험 호출 통과({}: 문서 {}, 팔 {}, 분석 {}{cap})",
                        tools.name(),
                        setup.record.docs,
                        setup.record.arm,
                        &setup.record.analysis[..16.min(setup.record.analysis.len())],
                    );
                    mcp.push(setup);
                }
                Ok((search, mcp))
            })();
            if let Some(signal) = ab::stop_signal() {
                match &prepared {
                    Ok(_) => eprintln!("멈춤: 준비 중에 신호 {signal} 를 받았다"),
                    Err(error) => eprintln!("멈춤: 준비 중에 신호 {signal} 를 받았다: {error:#}"),
                }
                drop(lock);
                std::process::exit(128 + signal);
            }
            let (search, mcp) = prepared?;
            let result = ab::run(&ab::RunOptions {
                tree: &tree,
                tree_fingerprint: &meta.tree,
                tasks: &tasks,
                reps,
                arms: &arms,
                seed,
                model: &model,
                claude: &claude,
                timeout: Duration::from_secs(timeout_secs),
                jobs,
                attempts,
                out: &out,
                search: search.as_ref(),
                mcp: &mcp,
                env_pass: &env_pass,
                signal: Some(&ab::STOP_SIGNAL),
                lock: Some(&lock),
            });
            match result {
                Ok(summary) => println!("{}", serde_json::to_string(&summary)?),
                // 멈춤 신호로 멈췄으면 오류(1)가 아니라 그 신호의 종료 코드로 끝난다(셸·감독 도구가 구별하게).
                Err(error) if ab::stop_signal().is_some() => {
                    eprintln!("멈춤: {error:#}");
                    drop(lock);
                    std::process::exit(128 + ab::stop_signal().unwrap_or(0));
                }
                Err(error) => return Err(error),
            }
        }
        Command::AbScore {
            runs,
            export,
            qrels,
            tasks,
            split,
            parts,
            qids,
            reps,
            arms,
            skip_arms,
            allow_partial,
            out,
        } => {
            ensure_private(&out)?;
            let export = fs::canonicalize(&export)
                .with_context(|| format!("{} 가 없다", export.display()))?;
            let meta = notes::read_export_meta(&export)?;
            let planned: Vec<String> = select_tasks(&tasks, None, split.as_deref(), &parts, &qids)?
                .into_iter()
                .map(|(qid, _)| qid)
                .collect();
            // 견줄 두 조건은 이름 글자순(a < b-bash < b-mcp < b-mcp-k10)으로 앞이 기준이다.
            let arms = ab::score_pair(&arms, &skip_arms)?;
            let summary = ab::score(&ab::ScoreOptions {
                runs: &runs,
                qrels: &qrels,
                tree: &export.join(notes::EXPORT_TREE),
                tree_fingerprint: &meta.tree,
                tasks: &planned,
                reps,
                arms,
                allow_partial,
                skip_arms: &skip_arms,
                out: &out,
            })?;
            println!("{}", serde_json::to_string(&summary)?);
        }
        Command::Judge {
            packets,
            model,
            out,
            qids,
            attempts,
            claude,
        } => {
            ensure_private(&out)?;
            let env_pass = ab::inherited_env_to_pass();
            let summary = judge::run(&judge::Options {
                packets: &packets,
                out: &out,
                model: &model,
                claude: &claude,
                attempts,
                qids: &qids,
                env_pass: &env_pass,
            })?;
            let mut line = serde_json::json!({
                "model": summary.model,
                "rubric": summary.rubric,
                "env": summary.env,
                "excerpt": summary.excerpt,
                "max_packet_chars": summary.max_packet_chars,
                "cli_versions": summary.cli_versions,
                "models": summary.models,
                "judged_now": summary.judged_now,
                "skipped": summary.skipped,
                "judged": summary.judged,
                "pending": summary.pending,
                "pairs": summary.pairs,
                "wall_secs": summary.wall_secs,
                "cost_usd": summary.cost_usd,
                "thinking_tokens": summary.thinking_tokens,
                "failed_attempts": summary.failed_attempts,
                "failed_cost_usd": summary.failed_cost_usd,
            });
            // 나눈 묶음에서만: 끝나지 않은 나뉜 질의에 이미 쓴 조각 비용(`cost_usd` 밖).
            if let (Some(parts), Some(cost)) =
                (summary.pending_parts, summary.pending_parts_cost_usd)
            {
                line["pending_parts"] = parts.into();
                line["pending_parts_cost_usd"] = cost.into();
            }
            println!("{line}");
        }
        Command::Pool {
            corpus,
            topics,
            runs,
            depth,
            extra,
            needs,
            max_chars,
            excerpt,
            seed,
            max_packet_chars,
            like,
            out_dir,
        } => {
            ensure_private(&out_dir)?;
            let config = notes::CorpusConfig::from_path(&corpus)?;
            let notes = notes::read_snapshot(&notes_dir(&cache, &config))?;
            // 판정자가 본 질의·정보 요구가 어느 파일에서 왔는지(`--like` 가 견준다).
            let topics_sha256 = pool::sha256_hex(
                &fs::read(&topics)
                    .with_context(|| format!("{} 를 읽지 못했다", topics.display()))?,
            );
            let needs_sha256 = match &needs {
                Some(path) => {
                    Some(pool::sha256_hex(&fs::read(path).with_context(|| {
                        format!("{} 를 읽지 못했다", path.display())
                    })?))
                }
                None => None,
            };
            let condition = serde_json::json!({
                "snapshot": notes.fingerprint,
                "seed": seed,
                "max_chars": max_chars,
                "excerpt": excerpt.label(),
                "topics_sha256": topics_sha256,
                "needs_sha256": needs_sha256,
                "max_packet_chars": max_packet_chars,
            });
            // 묶음을 쓰기 전에 앞 묶음과 견준다.
            let like_record = match &like {
                Some(dir) => {
                    let read = |name: &str| {
                        let path = dir.join(name);
                        fs::read(&path)
                            .with_context(|| format!("{} 를 읽지 못했다", path.display()))
                    };
                    let first_json = read("pool.json")?;
                    let first_tsv = read("pool.tsv")?;
                    let first: serde_json::Value = serde_json::from_slice(&first_json)
                        .with_context(|| format!("{}/pool.json 을 읽지 못했다", dir.display()))?;
                    let mismatches = pool::like_mismatches(&first, &condition)?;
                    ensure!(
                        mismatches.is_empty(),
                        "{} 의 묶음과 조건이 다르다 — {}",
                        dir.display(),
                        mismatches.join(" / ")
                    );
                    Some(serde_json::json!({
                        "pool_json_sha256": pool::sha256_hex(&first_json),
                        "pool_tsv_sha256": pool::sha256_hex(&first_tsv),
                    }))
                }
                None => None,
            };
            let docs: HashMap<String, pool::Doc<'_>> = notes
                .paths
                .iter()
                .zip(&notes.passages)
                .map(|((docid, path), passage)| {
                    (
                        docid.clone(),
                        pool::Doc {
                            path,
                            text: &passage.text,
                        },
                    )
                })
                .collect();
            let topics = pool::read_unique_pairs(&topics)?;
            let qids: Vec<String> = topics.iter().map(|(qid, _)| qid.clone()).collect();
            // run 은 지금 사본으로 만든 것이어야 한다. 사본을 다시 뜬 뒤 옛 run 으로 풀을 만들면
            // 순위는 옛 본문, 판정은 새 본문이 된다.
            // run 바이트가 조건 파일의 run_sha256 과, RRF run 의 구성 sha256 이 같이 넣은 구성 run 과 맞는지도 본다.
            // run 이 쓴 질의 파일(topics_sha256)이 --topics 와 같은지도 본다(글만 고친 질의 파일은 qid 가 같다).
            let corpus_now = format!("notes:{}", notes.fingerprint);
            let run_files = arms::pool_run_records(&runs, &corpus_now, &topics_sha256)?;
            let runs = runs
                .iter()
                .map(|path| Run::from_path(path))
                .collect::<Result<Vec<_>>>()?;
            let mut extra_docs = Vec::new();
            if let Some(path) = extra {
                let mut unknown_qids = BTreeSet::new();
                let mut missing = 0usize;
                for (qid, value) in pool::read_pairs(&path)? {
                    if !qids.contains(&qid) {
                        unknown_qids.insert(qid);
                        continue;
                    }
                    // 둘째 칸은 노트 경로(`ab-score` 의 unjudged.tsv 등)나 docid(`hapax-eval disagree`)다.
                    // 노트 경로는 `.md` 로 끝나고 docid 는 `n` + 16진수라 겹치지 않지만, 둘 다 맞으면 멈춘다.
                    let by_path = notes::docid(&value);
                    let docid = match (docs.contains_key(&value), docs.contains_key(&by_path)) {
                        (true, true) => {
                            bail!("추가 문서 {value} 가 docid 로도, 경로로도 사본에 있다")
                        }
                        (true, false) => value,
                        (false, true) => by_path,
                        (false, false) => {
                            missing += 1;
                            continue;
                        }
                    };
                    extra_docs.push((qid, docid));
                }
                ensure!(
                    unknown_qids.is_empty(),
                    "추가 문서의 qid {unknown_qids:?} 가 질의 목록에 없다"
                );
                ensure!(
                    missing == 0,
                    "추가 문서 {missing}개가 지금 사본에 없다(경로·docid 가 틀렸거나 말뭉치에서 빠진 노트)"
                );
            }
            let needs: HashMap<String, String> = match needs {
                Some(path) => pool::read_unique_pairs(&path)?.into_iter().collect(),
                None => HashMap::new(),
            };
            let (built, stats) = pool::build(&runs, &qids, depth, &extra_docs, seed);
            let written = pool::write(
                &out_dir,
                &built,
                &topics,
                &needs,
                &docs,
                max_chars,
                excerpt,
                max_packet_chars,
            )?;
            // `excerpt` 칸이 없는 pool.json 은 v2 전의 묶음이다(판정은 v1 로 읽는다). `topics_sha256`·`needs_sha256`
            // (정보 요구를 주지 않았으면 null)·`like`(`--like` 를 주지 않았으면 null)는 PR #10 리뷰 뒤에 더했다.
            let mut meta = serde_json::json!({
                "snapshot": notes.fingerprint,
                "depth": depth,
                "seed": seed,
                "max_chars": max_chars,
                "excerpt": excerpt.label(),
                "excerpt_radius": pool::EXCERPT_RADIUS,
                "max_excerpts": pool::MAX_EXCERPTS,
                "topics_sha256": condition["topics_sha256"],
                "needs_sha256": condition["needs_sha256"],
                "like": like_record,
                "runs": run_files,
                "pool": stats,
            });
            // 나눴으면(`--max-packet-chars` > 0) 한도·조각 구성·집계를 더한다. 0 이면 나누기 전과 바이트가 같다.
            pool::record_split(&mut meta, max_packet_chars, &written);
            fs::write(
                out_dir.join("pool.json"),
                serde_json::to_string_pretty(&meta)?,
            )?;
            let mut line = serde_json::json!({ "pool": stats, "snapshot": notes.fingerprint, "excerpt": excerpt.label() });
            if max_packet_chars > 0 {
                line["split_stats"] = serde_json::json!(written.stats);
            }
            println!("{line}");
        }
        Command::CliLatency {
            bin,
            corpus,
            arm,
            topics,
            warmup,
            passes,
            index_runs,
            refresh_trials,
            threads,
            raw,
        } => {
            if let Some(raw) = &raw {
                ensure_private(raw)?;
            }
            let manifest = cache
                .join("corpora")
                .join(&corpus)
                .join(format!("manifest-{}.json", arm.name()));
            let options = cli_latency::Options {
                bin: &bin,
                corpus: &corpus,
                arm: arm.name(),
                topics: pool::read_unique_pairs(&topics)?,
                warmup,
                passes,
                index_runs,
                refresh_trials,
                threads,
                manifest,
                raw: raw.as_deref(),
            };
            let summary = cli_latency::run(&options)?;
            println!("{}", serde_json::to_string(&summary)?);
        }
        Command::CliIncremental {
            bin,
            corpus,
            root,
            arms,
            edits,
            trials,
            rss_runs,
            query,
            topics,
            raw,
            seed,
        } => {
            let queries = match &topics {
                Some(path) => pool::read_unique_pairs(path)?,
                None => vec![("q".to_owned(), query)],
            };
            let options = cli_incremental::Options {
                bin: &bin,
                corpus: &corpus,
                root: &root,
                cache: cache.join("corpora").join(&corpus),
                arms: arms.iter().map(|a| a.name()).collect(),
                edits: edits
                    .iter()
                    .map(|e| cli_incremental::Edit::parse(e))
                    .collect::<Result<_>>()?,
                trials,
                rss_runs,
                queries,
                raw: raw.as_deref(),
                seed,
            };
            let summary = cli_incremental::run(&options)?;
            println!("{}", serde_json::to_string(&summary)?);
        }
        Command::CoreTune {
            arm,
            split,
            k1,
            b,
            k,
            threads,
        } => {
            let args = arms::TuneArgs {
                arm: arm.arm(),
                split,
                k1: if k1.is_empty() {
                    arms::GRID_K1.to_vec()
                } else {
                    k1
                },
                b: if b.is_empty() {
                    arms::GRID_B.to_vec()
                } else {
                    b
                },
                k,
                threads,
            };
            println!(
                "{}",
                serde_json::to_string(&arms::core_tune(&data, &args)?)?
            );
        }
        Command::CoreStageTune {
            arm,
            tune,
            split,
            k,
            threads,
        } => {
            let report = tune::core_stage_tune(
                &data,
                &tune::StageTuneArgs {
                    arm: arm.arm(),
                    family: tune,
                    split,
                    k,
                    threads,
                },
            )?;
            println!("{}", serde_json::to_string(&report)?);
        }
        Command::NotesCoreTune {
            corpus,
            arm,
            tune,
            topics,
            qrels,
            split,
            k,
            threads,
        } => {
            let config = notes::CorpusConfig::from_path(&corpus)?;
            let report = tune::notes_core_tune(
                &notes_dir(&cache, &config),
                &tune::NotesTuneArgs {
                    arm: arm.arm(),
                    family: tune,
                    topics: &topics,
                    qrels: &qrels,
                    split: &split,
                    k,
                    threads,
                },
            )?;
            println!("{}", serde_json::to_string(&report)?);
        }
        Command::CoreFuse {
            runs,
            latencies,
            rrf_k,
            depth,
            k,
            allow_ragged,
            out,
        } => {
            let report = arms::core_fuse(&arms::FuseArgs {
                runs: &runs,
                latencies: &latencies,
                rrf_k,
                depth,
                k,
                allow_ragged,
                out: &out,
            })?;
            println!("{}", serde_json::to_string(&report)?);
        }
        Command::NotesCoreIndex {
            corpus,
            arm,
            layout,
            text,
            compare_single,
            threads,
        } => {
            let config = notes::CorpusConfig::from_path(&corpus)?;
            let base = notes_dir(&cache, &config);
            ensure_private(&base)?;
            let report =
                arms::notes_core_index(&base, arm.arm(), layout, text, threads, compare_single)?;
            println!("{}", serde_json::to_string(&report)?);
        }
        Command::NotesCoreSearch {
            corpus,
            arm,
            layout,
            text,
            k1,
            b,
            field_b,
            field_w,
            delta,
            topics,
            k,
            out,
        } => {
            ensure_private(&out)?;
            let config = notes::CorpusConfig::from_path(&corpus)?;
            let report = arms::notes_core_search(
                &notes_dir(&cache, &config),
                &arms::NotesSearchArgs {
                    arm: arm.arm(),
                    layout,
                    text,
                    k1,
                    b,
                    field_b: optional_list(field_b.as_deref())?,
                    field_w: optional_list(field_w.as_deref())?,
                    delta,
                    topics: &topics,
                    k,
                    out: &out,
                },
            )?;
            println!("{}", serde_json::to_string(&report)?);
        }
        Command::NotesFuse {
            corpus,
            runs,
            rrf_k,
            depth,
            k,
            allow_ragged,
            out,
        } => {
            ensure_private(&out)?;
            let config = notes::CorpusConfig::from_path(&corpus)?;
            let report = arms::notes_fuse(
                &notes_dir(&cache, &config),
                &arms::NotesFuseArgs {
                    runs: &runs,
                    rrf_k,
                    depth,
                    k,
                    allow_ragged,
                    out: &out,
                },
            )?;
            println!("{}", serde_json::to_string(&report)?);
        }
        Command::NotesFieldStats { corpus, args } => {
            let config = notes::CorpusConfig::from_path(&corpus)?;
            let report = field_stats::notes(&notes_dir(&cache, &config), &args)?;
            println!("{}", serde_json::to_string(&report)?);
        }
        Command::FieldStats { args, every } => {
            let report = field_stats::miracl(&data, &args, every)?;
            println!("{}", serde_json::to_string(&report)?);
        }
        Command::CoreQueryTerms { arm, split, out } => {
            let report = arms::core_query_terms(&data, arm.arm(), split, &out)?;
            println!("{}", serde_json::to_string(&report)?);
        }
    }
    Ok(())
}

/// 질의마다 분석기가 낸 토큰 열을 `qid<TAB>토큰 공백 구분` 줄로 만든다(질의 순서). 토큰이 없으면 둘째 칸이 빈다.
/// 토큰 수 합과 토큰 없는 질의 수도 돌려준다. 토큰에 공백이 들면 줄 꼴이 깨지므로 멈춘다.
fn analyze_topics(
    analyzer: &hapax_core::analysis::Analyzer,
    topics: &[(String, String)],
) -> Result<(String, usize, usize)> {
    let mut text = String::new();
    let (mut tokens, mut empty) = (0usize, 0usize);
    for (qid, query) in topics {
        let terms = analyzer.terms(query)?;
        ensure!(
            terms
                .iter()
                .all(|term| !term.chars().any(char::is_whitespace)),
            "{qid}: 공백이 든 토큰이 있다 — 공백 구분 출력으로 쓸 수 없다"
        );
        tokens += terms.len();
        empty += usize::from(terms.is_empty());
        text.push_str(&format!("{qid}\t{}\n", terms.join(" ")));
    }
    Ok((text, tokens, empty))
}

fn write_run(path: &Path, tag: &str, results: &[(String, baseline::Hits)]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut out = BufWriter::new(File::create(path)?);
    for (qid, hits) in results {
        write_ranking(
            &mut out,
            qid,
            hits.iter().map(|(docid, score)| (docid.as_str(), *score)),
            tag,
        )?;
    }
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 합성 질의: M 은 "형태소" 를 두 토큰으로 쪼개고(M 분할) ws 는 어절을 그대로 둔다. 같은 분석기라 색인과 맞는다.
    #[test]
    fn notes_analyze_writes_token_lines_per_arm() {
        let topics = vec![
            (
                "q1".to_owned(),
                "형태소 분석기는 검색을 어떻게 돕나요?".to_owned(),
            ),
            ("q2".to_owned(), "?!".to_owned()),
        ];
        let ws = hapax_core::analysis::Analyzer::new(Arm::Ws).unwrap();
        let (text, tokens, empty) = analyze_topics(&ws, &topics).unwrap();
        assert_eq!(text, "q1\t형태소 분석기는 검색을 어떻게 돕나요\nq2\t\n");
        assert_eq!((tokens, empty), (5, 1));
        let m = hapax_core::analysis::Analyzer::new(Arm::M).unwrap();
        let (text, tokens, empty) = analyze_topics(&m, &topics).unwrap();
        assert_eq!(text, "q1\t형태 소 분석 기 검색 돕\nq2\t\n");
        assert_eq!((tokens, empty), (6, 1));
    }

    /// `cli-incremental` 의 기본 arm 은 CLI 의 셋(기본값 m-mixed 포함)이다. `--topics` 는 `--query` 와 함께 쓸 수
    /// 없고, 없으면 질의 하나(`hapax`)다.
    #[test]
    fn cli_incremental_defaults_to_all_cli_arms_and_takes_topics() {
        let base = [
            "hapax-bench",
            "cli-incremental",
            "--bin",
            "h",
            "--corpus",
            "c",
            "--root",
            "r",
        ];
        let parse = |extra: &[&str]| Cli::try_parse_from(base.iter().chain(extra));
        let Command::CliIncremental {
            arms,
            query,
            topics,
            raw,
            ..
        } = parse(&[]).unwrap().command
        else {
            panic!("cli-incremental 가 아니다");
        };
        assert_eq!(arms, [CliArm::Ws, CliArm::M, CliArm::MMixed]);
        assert!(arms.contains(&CliArm::DEFAULT));
        assert_eq!((query.as_str(), topics, raw), ("hapax", None, None));
        let Command::CliIncremental { topics, raw, .. } =
            parse(&["--topics", "t.tsv", "--raw", "o.jsonl"])
                .unwrap()
                .command
        else {
            panic!("cli-incremental 가 아니다");
        };
        assert_eq!(topics, Some(PathBuf::from("t.tsv")));
        assert_eq!(raw, Some(PathBuf::from("o.jsonl")));
        assert!(parse(&["--topics", "t.tsv", "--query", "x"]).is_err());
    }

    /// 엔진 팔 넷을 명령행에서 받고(core `Arm` 은 g·m-mixed 를 명령행에서 숨긴다), m-mixed 는 사전이 분해하는
    /// 복합어의 원형을 첫 조각과 같은 위치에 함께 낸다. 출력 열에서는 원형이 그 첫 조각 바로 앞에 온다.
    #[test]
    fn notes_analyze_takes_engine_arms_and_m_mixed_keeps_originals() {
        for (name, arm) in [
            ("ws", Arm::Ws),
            ("m", Arm::M),
            ("g", Arm::G),
            ("m-mixed", Arm::MMixed),
        ] {
            let cli = Cli::try_parse_from([
                "hapax-bench",
                "notes-analyze",
                "--arm",
                name,
                "--topics",
                "t.tsv",
                "--out",
                "o.tsv",
            ])
            .unwrap();
            let Command::NotesAnalyze { arm: parsed, .. } = cli.command else {
                panic!("notes-analyze 가 아니다");
            };
            assert_eq!(parsed.arm(), arm);
        }
        let topics = vec![
            ("q1".to_owned(), "무궁화 수영장에선 갔다".to_owned()),
            ("q2".to_owned(), "쿠버네티스".to_owned()),
        ];
        let m = hapax_core::analysis::Analyzer::new(Arm::M).unwrap();
        let (text, tokens, _) = analyze_topics(&m, &topics).unwrap();
        assert_eq!(text, "q1\t무궁 화 수영 장 가\nq2\t쿠 버네 티스\n");
        assert_eq!(tokens, 8);
        let mixed = hapax_core::analysis::Analyzer::new(Arm::MMixed).unwrap();
        let (text, tokens, _) = analyze_topics(&mixed, &topics).unwrap();
        assert_eq!(
            text,
            "q1\t무궁화 무궁 화 수영장 수영 장 갔 가\nq2\t쿠 버네 티스\n"
        );
        assert_eq!(tokens, 11);
        // 원형은 첫 조각과 같은 위치다(무궁화·무궁 = 0, 수영장·수영 = 2). 사전 밖 단어(q2)는 원형이 따로 없어 M 과 같다.
        let positions: Vec<(String, u32)> = mixed
            .tokens(&topics[0].1)
            .unwrap()
            .into_iter()
            .map(|t| (t.text, t.position))
            .collect();
        let expected = [
            ("무궁화", 0),
            ("무궁", 0),
            ("화", 1),
            ("수영장", 2),
            ("수영", 2),
            ("장", 3),
            ("갔", 4),
            ("가", 4),
        ];
        assert_eq!(
            positions,
            expected
                .iter()
                .map(|&(t, p)| (t.to_owned(), p))
                .collect::<Vec<_>>()
        );
    }

    /// 가짜 저장소(`.git` 폴더 + data/private)에서 공개 경로로 새는 길을 막는지 본다.
    #[cfg(unix)]
    #[test]
    fn private_outputs_cannot_reach_public_paths() {
        let base = std::env::temp_dir().join(format!("hapax-private-{}", std::process::id()));
        let repo = base.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join("data/private")).unwrap();
        fs::create_dir_all(repo.join("crates/x")).unwrap();
        fs::create_dir_all(base.join("outside")).unwrap();
        assert!(ensure_private(&repo.join("data/private/a/b.jsonl")).is_ok());
        assert!(ensure_private(&base.join("outside/new/c.jsonl")).is_ok());
        assert!(ensure_private(&repo.join("results/x.jsonl")).is_err());
        // 하위 폴더 기준 경로, `..` 로 빠져나가기, 아직 없는 꼬리의 `..`.
        assert!(ensure_private(&repo.join("crates/x/../../results/x")).is_err());
        assert!(ensure_private(&repo.join("data/private/../../results/x")).is_err());
        assert!(ensure_private(&repo.join("data/private/new/../../x")).is_err());
        // data/private 안의 심볼릭 링크가 공개 경로를 가리키는 경우.
        fs::create_dir_all(repo.join("results")).unwrap();
        std::os::unix::fs::symlink(repo.join("results"), repo.join("data/private/link")).unwrap();
        assert!(ensure_private(&repo.join("data/private/link/x.jsonl")).is_err());
        // 끊긴 링크(대상이 아직 없다)를 거쳐 공개 경로에 쓰는 경우.
        std::os::unix::fs::symlink(
            repo.join("results/dangle.jsonl"),
            repo.join("data/private/dangle.jsonl"),
        )
        .unwrap();
        assert!(ensure_private(&repo.join("data/private/dangle.jsonl")).is_err());
        std::os::unix::fs::symlink(repo.join("gone"), repo.join("data/private/gone")).unwrap();
        assert!(ensure_private(&repo.join("data/private/gone/x.jsonl")).is_err());
        // 작업 트리의 `.git` 이 파일이어도(worktree) 루트로 본다.
        let worktree = base.join("worktree");
        fs::create_dir_all(&worktree).unwrap();
        fs::write(worktree.join(".git"), "gitdir: elsewhere\n").unwrap();
        assert!(ensure_private(&worktree.join("cache/notes")).is_err());
        fs::remove_dir_all(&base).unwrap();
    }
}
