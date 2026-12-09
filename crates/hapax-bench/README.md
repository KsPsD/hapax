# hapax-bench

공개 벤치마크(MIRACL-ko)를 받아 검증하고, tantivy BM25 기준선으로 TREC run 을 만든다.

## 사용

```sh
hapax-bench fetch                                   # 매니페스트대로 받고 크기·sha256 대조
hapax-bench index  --arm m [--threads 4]            # 기준선 색인(ws | m)
hapax-bench search --arm m --split dev [--k 100] [--out x.run]   # 기본 출력 $CACHE/runs/miracl-ko-dev-m.run
hapax-bench query-stats --split dev                 # 분석기만 돌려 질의당 단어 수(색인 불필요)
```

모든 명령은 `--cache <폴더>` 를 받는다.

## 두 기준선

| 팔 | 분석 |
|---|---|
| `ws` | tantivy 기본 토크나이저. 영숫자 경계로 자르고 40바이트 이상 토큰을 버린 뒤 소문자로 바꾼다. 한국어는 어절 단위가 된다 |
| `m` | lindera 7.3 + ko-dic(mecab-ko-dic 2.1.1). Lucene Nori 기본값을 따른다: 복합어·활용형 분해(`discard`), 기본 품사 30개 제외, 구두점 제외, 소문자 |

- 두 팔 모두 tantivy 0.27 BM25(k1 1.2, b 0.75)다. 질의는 분석한 단어를 SHOULD 로 묶는다.
- `m` 의 구두점 제외는 Nori `KoreanTokenizer.isPunctuation` 을 옮긴 것이다. `--keep-punct` 를 주면 구두점을 남긴다.
- 정의와 결과는 [results/w1-miracl-baselines.md](../../results/w1-miracl-baselines.md) 에 있다. Nori 와 다른 점도 거기 적었다.

## 캐시

데이터·색인·run 은 저장소 밖 캐시에 둔다. 위치는 아래 순서로 처음 정해진 것을 쓴다.

1. `--cache`
2. `$HAPAX_CACHE`
3. `$XDG_CACHE_HOME/hapax`
4. `~/.cache/hapax`

```text
<캐시>/
├── miracl-ko/
│   ├── corpus/  topics/  qrels/    # fetch 가 받은 원본(sha256 대조)
│   ├── index-ws/                   # index 가 만든 색인
│   └── index-m/
└── runs/miracl-ko-<split>-<arm>.run
```

받기는 `curl` 을 쓴다. 연결이 30초 안에 안 되거나 60초 동안 초당 10 KiB 아래로 떨어지면 중단한다.

## 비공개 노트 평가

자기 노트 폴더로 같은 기준선을 돌리고, 판정 풀과 LLM 판정까지 만든다. 출력은 모두 비공개다. 명령은 저장소 안 공개 경로에 쓰려 하면 거부한다(`data/private/` 아래나 저장소 밖만 허용).

```sh
hapax-bench seeds --sessions <세션 기록 폴더> --root <노트 경로 조각> --out seeds.jsonl   # 실제 검색 요구의 씨앗
hapax-bench notes-snapshot --corpus corpus.json                     # 노트를 사본 하나로 얼린다
hapax-bench notes-index    --corpus corpus.json --arm m
hapax-bench notes-search   --corpus corpus.json --arm m --topics topics.tsv --out m.run
hapax-bench pool  --corpus corpus.json --topics topics.tsv --run ws.run --run m.run \
                  [--extra extra.tsv] [--needs needs.tsv] --out-dir packets   # 판정 풀·묶음
hapax-bench judge --packets packets --model opus --out judgments/opus [--qid q1]   # LLM 판정 → qrels
```

- **말뭉치 설정**(JSON, 저장소 밖에 둔다): `{"name": "notes", "root": "/path/to/notes", "exclude_dirs": ["Archive/"], "exclude_if_contains": ["회사명"]}`. 무엇을 빼는지 자체가 사적 정보라서 설정 파일로 둔다.
- **사본.** 노트 폴더는 계속 바뀐다. 색인·검색·풀은 `notes-snapshot` 이 뜬 사본(`$CACHE/notes/<이름>/snapshot.jsonl`)만 읽는다. 색인 조건의 말뭉치 지문은 이 사본의 sha256 이다.
- **docid** 는 노트 상대 경로의 FNV-1a 64 해시(`n` + 16진수)다.
- **풀**은 질의마다 run 들의 상위 `--depth`(기본 10)와 `--extra` 문서의 합집합이다. (시드, qid)로 섞어서 판정자는 어느 run 이 무엇을 냈는지 모른다.
- **판정**은 묶음마다 새 맥락의 `claude -p` 를 부른다. 도구와 MCP 는 끈다. 판정 기준은 [src/judge_rubric.md](src/judge_rubric.md)(0 관련 없음 · 1 일부 관련 · 2 핵심)이고, 그 지문을 `summary.json` 에 적는다. 답의 문서 집합이 풀과 다르면 다시 부른다. 이미 판정한 질의는 건너뛰어 끊긴 판정을 이어 간다. 판정 일치도는 `hapax-eval agree` 로 잰다.

## 결정성과 색인 지문

- **결정적 색인.** 쓰기 스레드 하나, 세그먼트 하나로 색인한다. 그래서 같은 `--k` 로 검색하면 점수와 동점 순서가 빌드마다 같다.
  - 동점은 말뭉치 순서가 앞선 문서가 먼저다.
  - 점수의 마지막 비트와 근접 동점 순서는 `--k` 에도 달려 있다. 결과 문서의 run sha256 은 `--k 100` 값이다.
  - 세그먼트가 둘 이상 생기면 오류로 멈춘다.
  - `--threads` 는 형태소 분석 스레드 수다.
- **색인 지문.** 색인 폴더의 `hapax-index.json` 에 색인을 만든 조건을 적는다: 팔, 분석 지문, 말뭉치 지문, 문서 수. `search` 는 이 조건을 지금 코드와 대조해, 다르면 오류로 멈춘다.
  - 분석 지문은 분석 규칙 상수(정지 품사·구두점 범주·분해 방식 등), 스키마, Cargo.lock 의 tantivy·lindera·유니코드 범주표 판, 탐침 문장의 분석 결과, 분석 코드 개정 번호(`ANALYSIS_REVISION`)를 해시한다.
  - 말뭉치 지문은 파일 sha256 과 문서 구성 규칙(제목과 본문을 잇는 방식)을 해시한다.
  - 지문 값은 테스트로 고정돼 있다. 지문이 바뀌면 테스트가 깨지고, 그것이 색인을 다시 만들라는 신호다.
  - 잡지 못하는 것:
    - 분석이나 말뭉치 읽기·문서 구성의 논리만 바뀌고 위 값이 모두 그대로인 변화. 그런 변경을 할 때는 개정 번호를 올린다.
    - 툴체인. ws 의 영숫자 판정과 두 팔의 소문자화는 rustc 판에 딸린 유니코드 표를 쓴다. 결과 문서의 수치는 rustc 1.100(Unicode 18)으로 냈다.
- **사전.** `m` 의 형태소 사전은 lindera 가 빌드 때 받아 바이너리에 넣는다(sha256 고정). 그래서 첫 빌드에 네트워크가 필요하다.
