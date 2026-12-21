<div align="center">

# hapax

**평문을 어떻게 색인하면 더 잘, 더 빨리 찾는가 — 측정으로 답하는 Rust 검색 엔진**

[![CI](https://github.com/KsPsD/hapax/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/KsPsD/hapax/actions/workflows/ci.yml)
[![MSRV](https://img.shields.io/badge/rust-1.89%2B-orange?logo=rust)](Cargo.toml)
[![status](https://img.shields.io/badge/status-week%204%20of%204-blue)](#로드맵)

<sub><i>hapax legomenon</i> — 말뭉치에 딱 한 번 나오는 단어. 드문 단어일수록 정보량이 크다(IDF 의 직관).</sub>

[결과](#결과) · [빠른 시작](#빠른-시작) · [CLI](#cli-hapax-search) · [MCP](#mcp-hapax-mcp) · [평가 방법](#평가-방법) · [구성](#구성) · [로드맵](#로드맵) · [개발](#개발) · [License](#license)

</div>

---

hapax 는 평문(마크다운 노트·문서) 말뭉치를 위한 어휘 검색 엔진이다. 기능을 늘리기보다 한 질문을 깊게 판다: **평문을 어떻게 색인하면 더 잘 찾는가.** 근거는 수식과 측정으로 대고, "더 잘 찾는다"는 숫자로만 말한다. 최종 판정은 에이전트가 같은 과제를 더 적은 도구 호출·토큰으로 푸는지이고, 엔진을 손볼 때는 고정된 질의·정답 세트의 지표를 본다.

- **평가기가 먼저다.** 엔진보다 평가기 [`hapax-eval`](crates/hapax-eval)을 먼저 만들었다. 모든 비교는 Δ, 95% CI, p, MDE(minimum detectable effect)를 함께 낸다.
- **다시 돌리면 같은 숫자가 나온다.** 공개 데이터는 리비전과 sha256 을 고정한다. 색인을 다시 만들어도 같은 `--k` 의 run 이 바이트 단위로 같고, run 은 sha256 으로 기록한다.
- **정확성은 대조로 확인한다.** 지표는 손으로 계산한 사례와 맞추고, 엔진은 압축 없이 직접 계산한 oracle 과 top-k 가 100% 같아야 한다.
- **Rust 만 쓴다.** 엔진과 평가 도구 모두 Rust 다. 순위 함수의 성질은 Lean 4 로 증명한다.

## 결과

MIRACL 한국어 dev(213 질의)에서 잰 BM25 다. tantivy 두 줄이 1주 차 베이스라인이고, hapax ws·M 두 줄이 2주 차에 직접 만든 엔진([`hapax-core`](crates/hapax-core))이다. G·M-mixed·RRF 는 3주 차의 비교 팔이다.

| 시스템 | 분석 | nDCG@10 | Recall@20 | Recall@100 | 색인 크기 | 질의 p95 |
|---|---|--:|--:|--:|--:|--:|
| tantivy BM25 | 어절 (ws) | 0.2626 | 0.3323 | 0.4329 | 199.5 MB | 1.2 ms |
| tantivy BM25 | 형태소 (M) | 0.4203 | 0.6205 | 0.8268 | 124.5 MB | 6.6 ms |
| hapax BM25 (k1 0.9, b 0.4) | 어절 (ws) | 0.2949 | 0.3725 | 0.4869 | 246.7 MB | 2.5–3.1 ms |
| hapax BM25 (k1 0.9, b 0.4) | 형태소 (M) | 0.4508 | 0.6658 | **0.8568** | 194.3 MB | 19.5–20.6 ms<br>(W3 21.4–21.9 ms) |
| hapax BM25 (k1 0.9, b 0.4) | 한글·한자 bigram (G) | 0.4437 | 0.6183 | 0.8069 | 463.3 MB | 17.5–19.7 ms |
| hapax BM25 (k1 0.9, b 0.4) | 형태소 + 복합어 원형 (M-mixed) | 0.4080 | 0.6083 | 0.8038 | 218.4 MB | 23.9–24.8 ms |
| hapax RRF(G, M) | G 와 M 의 상위 100 을 순위로 합침 | **0.5143** | **0.6909** | 0.8550 | 657.6 MB | 36.8–38.0 ms |
| Pyserini BM25 <sub>참고</sub> | Lucene Nori | 0.453 | — | 0.858 | — | — |

- **MIRACL 에서는 형태소 분석이 실질적인 베이스라인이다.** M − ws 의 nDCG@10 Δ 는 +0.158(95% CI [+0.117, +0.199])이다. 정답을 100위 안에 하나도 넣지 못하는 질의가 41% 에서 9% 로 준다.
- **개인 노트 파일럿에서는 방향이 반대였다.** 노트 5,833개·실제 요구 질의 20개 파일럿에서 M − ws 는 nDCG@10 Δ −0.110(95% CI [−0.214, −0.009], p 0.056 으로 경계선)이다. 판정 조건을 바꾼 네 판정 모두 M 이 낮았다. 가설은 ko-dic 이 기술 노트의 외래어·제품명을 문맥마다 다르게 조각내는 것이다("노션" → "놀", "노션 페이지" → "노·션·페이지"). 판정 신뢰도·MDE 와 함께 [results/w1-vault-pilot.md](results/w1-vault-pilot.md) 에 있다. 이 방향은 아래 잠금셋에서 재현되지 않았다.
- **노트 잠금셋(질의 80개)에서는 M-mixed 가 ws 를 넘었다. 그래서 CLI 기본값을 m-mixed 로 바꿨다.** 노트 5,872개에서 판정 전에 정한 규칙으로 일곱 팔을 비교했다. ws 대비 nDCG@10 Δ 는 M-mixed +0.063(95% CI [+0.017, +0.111], Holm p 0.034), RRF(G, M) +0.057, RRF(ws, G, M) +0.054 로 셋이 승격했고 서로 갈리지 않는다. M 은 +0.047(Holm p 0.089)로 보류다. 팔 하나라 가장 싼 M-mixed 를 골랐고, 가장 큰 노트 말뭉치에서 새 프로세스 1회 왕복 p95 가 0.79–0.82 s 로 1 s 조건 안이다. 판정은 Sonnet·Haiku 가 따로 하고 갈린 9.4% 만 Opus 가 정했다(선형 κ 0.849). 파일럿과 방향이 반대인 까닭은 판정자·질의 구성·엔진이 모두 달라 가를 수 없다. [results/w3-vault-lock.md](results/w3-vault-lock.md) 에 있다.
- **채점 식을 바꿔도 같은 노트 잠금셋에서 BM25 (0.9, 0.4) 를 넘지 못했다. 그래서 기본값은 그대로다.** BM25F(노트 필드 title·heading·body), BM25+(δ 1), 개발 40질의로 다시 고른 (k1, b) 를 같은 승격 규칙으로 M-mixed BM25 (0.9, 0.4) 와 비교했다. 후보 넷의 nDCG@10 Δ 는 −0.016 … −0.002 로 모두 음수이고, 가장 큰 BM25F 도 −0.002(95% CI [−0.021, +0.016])다. MIRACL dev 에서는 BM25F 가 nDCG@10 을 올렸지만(M-mixed +0.014, CI [+0.006, +0.022]) 노트 잠금에서는 가를 수 없었다(CI 가 MIRACL 이득 크기를 포함한다). 개발 40 에서 고른 이득(BM25F +0.026)은 잠금에서 사라졌다. 필드 블록 색인(판 2)·BM25F·BM25+ 는 벤치 옵션으로만 남긴다. [results/w4-bm25f.md](results/w4-bm25f.md) 에 있다.
- **검색 도구는 에이전트를 더 싸게 했다. 더 많이 찾게 했는지는 이 파일럿으로 가르지 못했다.** 같은 노트·과제 20개를 Claude Code(Sonnet 5.5)에게 과제 × 조건마다 3번씩 줬다. 조건 A 는 Read·Grep·Glob 만 쓰고, 조건 B 는 여기에 Bash 로 BM25 검색 명령을 더 쓴다(작업 폴더 안 읽기 전용 셸 명령도 열려 있었다). 첫 답 노트가 관련 있는 비율(도달률)은 A 0.933, B 0.983 이다(Δ +0.050, 95% CI [0.000, +0.150]). A 가 이미 20과제 중 18과제에서 3번 다 닿아서 차이가 날 여지가 거의 없었다. 처리한 입력 토큰은 B 가 42% 적었다(Δ 의 95% CI 를 A 평균에 견주면 −72% … −18%). 턴은 30%, 시간은 34%, 명목 비용은 35% 줄었다. [results/w2-agent-ab.md](results/w2-agent-ab.md) 에 있다.
- **본실험(평가셋 120과제)에서 검색 도구는 Haiku 에이전트를 더 싸게 했고, 찾는 비율은 떨어뜨리지 않았다. Sonnet 에서는 토큰 절감이 관측되지 않았다.** 조건 B 는 이제 MCP 검색 도구 하나(`hapax mcp`, M-mixed)다. Claude Code(Haiku 5.5)에게 과제 × 조건마다 3번씩 줬다. 도달률은 A 0.972, B 0.981 이다(Δ +0.008, 95% CI [0.000, +0.019]). A 가 이미 97% 를 닿아서 이번에도 차이가 날 여지가 거의 없었다. 처리한 입력 토큰은 B 가 32% 적었다(Δ 의 95% CI 를 A 평균에 견주면 −47% … −18%). 도구 호출은 40%, 시간은 27% 줄었다. Sonnet 5.5 에게 잠금 40과제를 한 번씩 준 방향 확인에서는 처리 입력 토큰 Δ 가 +9% 다(95% CI [−18%, +33%]). [results/w3-agent-ab.md](results/w3-agent-ab.md) 에 있다.
- **검색 도구가 hit 를 10개까지만 내게 하자 Sonnet 에이전트도 토큰을 덜 썼다. 그래서 `hapax mcp` 의 기본 상한을 10 으로 바꿨다.** 같은 120과제를 Sonnet 5.5 에게 조건마다 두 번씩 줬다. 상한 10 의 도구는 상한 없는 도구(기본 20개)보다 처리 입력 토큰이 20.5% 적다(Δ 의 95% CI 를 상한 없는 쪽 평균에 견주면 −25.5% … −15.6%). 도달률은 둘 다 0.992 다. Haiku 5.5 에서도 27% 적고, 도달률은 0.979 → 0.983 이다. 에이전트는 검색을 15–18% 더 불렀지만 검색 결과 합계가 38–44% 줄었다. 도구 없는 A 와 견주면 상한 10 의 도구가 11.6% 적다(CI −22.4% … −1.4%). 다만 상위 5과제가 감소분의 절반이라 경계선이다. [results/w4-k10-ab.md](results/w4-k10-ab.md) 에 있다.
- **hapax 엔진은 tantivy M 을 이긴다. 이긴 몫은 BM25 매개변수에서 온다.** (k1, b) 를 tantivy 고정값 (1.2, 0.75)에서 Pyserini 기본값 (0.9, 0.4)로 바꾸면 dev nDCG@10 Δ +0.0305(95% CI [+0.0091, +0.0523]), train +0.0366 으로 승격이다. Pyserini 와의 차이(0.033)도 0.002 로 준다. 같은 (1.2, 0.75)에서는 hapax 가 0.0048 낮은데, 문서 길이를 tantivy 처럼 1바이트로 양자화하면 넷째 자리까지 같아진다.
- **엔진 top-100 은 oracle 과 모두 같다.** 1,081 질의 × 매개변수 두 벌 × arm 둘에서 (docid, 점수 비트)까지 같다.
- **hapax 의 색인 크기에는 위치(M 74.6 MB)가 들어 있다.** 위치를 빼고 tantivy 쪽의 쓰지 않는 doc store 등(6.0 MB)도 빼서 같은 조건으로 견주면, hapax 가 M 에서 1.1% 크고 ws 에서 4.3% 작다. 포스팅만 보면 hapax 가 작다(포스팅당 M 1.68 B 대 1.82 B). 질의는 느리다. M 의 p95 가 3배, p50 이 8배다. 상위 k 에 못 드는 문서를 건너뛰지 않고 모든 포스팅을 채점하기 때문이다. 수치·원인 분해·재현 절차는 [results/w2-engine-core.md](results/w2-engine-core.md) 에 있다.
- **두 분석기의 순위를 합치면 M 단독을 넘는다.** RRF(G, M) − M 은 dev nDCG@10 Δ +0.0635(95% CI [+0.0390, +0.0886]), train +0.0240 으로 승격 규칙을 넘는다. G 단독은 M 과 비슷하거나(dev) 낮지만(train), 질의마다 이기는 팔이 달라 합치면 오른다. 원형을 남기는 M-mixed 는 M 보다 0.042 낮다. 주된 요인은 의문문 질의의 `인가`·`인가요` 같은 활용형 원형으로 보인다. 이 원형이 질의 단어가 되어 높은 idf 를 받는다. Lucene + Nori `mixed` 도 원형을 따로 채점하므로(그래프 질의의 독립 `TermQuery`) mixed 방식의 성질로 읽는다. 비용은 색인 3.4배, 한 스레드에서 차례로 돌린 p95 1.7배다. 노트 잠금셋에서는 M-mixed 가 M 과 갈리지 않았다(위). [results/w3-analyzers.md](results/w3-analyzers.md) 에 있다.
- 측정 환경: 4 vCPU ARM64(W3 는 8 vCPU), 질의는 단일 스레드, warm cache 에서 쟀다. G·M-mixed·RRF 행과 M 행 괄호 안의 지연은 W3 측정이다. 장비가 다른 값끼리 견주지 않는다. RRF 지연은 두 팔을 차례로 돈 합 + 합치기다. 수치·해석·재현 절차는 [results/w1-miracl-baselines.md](results/w1-miracl-baselines.md) 에 있다.

## 빠른 시작

필요한 것: Rust 1.89 이상, `curl`. 첫 빌드 때는 형태소 사전을 받으므로 네트워크가 필요하다. 캐시용 디스크는 약 0.6 GB 다.

```sh
git clone https://github.com/KsPsD/hapax.git && cd hapax
cargo build --release
B=target/release

$B/hapax-bench fetch                           # MIRACL-ko 받기(≈ 216 MiB), sha256 대조
for arm in ws m; do
  $B/hapax-bench index  --arm $arm             # 4 vCPU 에서 arm 마다 1~2분
  $B/hapax-bench search --arm $arm --split dev
done

Q=~/.cache/hapax/miracl-ko/qrels/dev.tsv
R=~/.cache/hapax/runs
$B/hapax-eval eval    --qrels $Q --run $R/miracl-ko-dev-ws.run --run $R/miracl-ko-dev-m.run
$B/hapax-eval compare --qrels $Q --base $R/miracl-ko-dev-ws.run --run $R/miracl-ko-dev-m.run
```

`compare` 는 마지막 줄에 판정을 낸다.

```text
판정 miracl-ko-dev-m: 승격 — ✓ nDCG@10 개선 CI 하한 +0.1173 > 0, ✓ nDCG@10 Holm p 0.0001 < 0.05 (묶음 1), ✓ Recall@20 개선 CI 하한 +0.2331 > −0.02
```

데이터·색인·run 은 저장소 밖 캐시(기본 `~/.cache/hapax`)에 쌓인다. 위치는 `--cache` 나 `HAPAX_CACHE` 로 바꾼다.

## CLI: `hapax search`

에이전트가 셸에서 부르는 검색 명령이다. 데몬 없이 바이너리 하나와 말뭉치별 색인 파일로 돈다. 말뭉치를 이름으로 고르고, 질의마다 폴더를 stat 해 색인이 낡았으면 다시 만든 뒤 답한다. **조용히 낡은 결과는 주지 않는다.**

```sh
mkdir -p ~/.config/hapax/corpora
cat > ~/.config/hapax/corpora/notes.json <<'JSON'
{"name": "notes", "root": "/path/to/notes", "exclude_dirs": [], "exclude_if_contains": []}
JSON

$B/hapax search "검색할 말" --corpus notes            # 사람용: 점수  경로:시작줄-끝줄  [H1 › H2] + snippet
$B/hapax search "검색할 말" --corpus notes --json -k 5 # 한 줄 JSON(64 KiB 이하)
$B/hapax status --corpus notes                        # arm 마다 색인 유무·낡은 정도
```

- hit 마다 절대 경로, 줄 범위, 헤딩 경로, 320자 이하 snippet 이 붙는다. 에이전트는 그 줄만 열어 보면 된다.
- 기본값은 m-mixed 분석(형태소 + 복합어·활용형 원형), BM25 (k1 0.9, b 0.4), k 20, `--refresh auto` 다. `--arm ws`·`--arm m` 으로 바꿀 수 있다. `--refresh never` 는 옛 색인으로 답하고 낡은 정도(추가·변경·삭제 수)를 응답에 싣는다.
- hit 마다 원본 파일의 sha256 을 색인 때와 견줘, 색인 뒤 바뀐 파일이면 `"stale": true` 를 단다.
- 노트 말뭉치 셋(184–8,188 파일)에서 질의마다 새 프로세스로 띄운 1회 왕복 p95 는 기본값 m-mixed 136–816 ms, ws 15–120 ms 다(말뭉치가 그대로이고 페이지 캐시가 데워진 상태). 가장 큰 말뭉치의 m-mixed 는 리뷰 재측정에서 841–896 ms 라 1 s 까지 여유가 0.1–0.2 s 뿐이다.
- 파일 내용이 바뀐 뒤 첫 질의는 바뀐 파일만 분석해 이전 색인과 병합하고(가장 큰 말뭉치에서 전체 재색인은 기본 8 스레드로 8.1–8.9 s), 이어 hit 파일의 줄을 다시 분석해 snippet 을 만든다. **m-mixed 는 이 첫 질의가 질의에 따라 1 s 를 넘는다.** 가장 큰 말뭉치에서 파일 하나를 고친 뒤 노트 파일럿 질의 20개 × 3바퀴로 재면 p50 0.71 s, p95 1.11 s 이고 60회 가운데 7회가 1 s 를 넘었다(같은 측정의 ws 는 p95 0.65 s). snippet 이 가벼운 질의 하나(`hapax`)로 재면 p50 0.48 s, 최댓값 0.53 s 였다. ws·M 은 그 질의로 파일 100개까지 고쳐도 0.7 s 안이었다. 내용 없이 크기·mtime 만 바뀌면 재색인하지 않는다. M·M-mixed 는 바이너리의 페이지 캐시가 비어 있으면 사전 적재가 약 0.6–0.7 s 늘어 첫 질의가 1초 근처이거나 넘는다(m-mixed 는 가장 큰 말뭉치에서 1.05–1.08 s). 수치는 [results/w2-cli.md](results/w2-cli.md) 와 [results/w3-vault-lock.md](results/w3-vault-lock.md#cli-비용) 에 있다.
- 응답 형식·신선도 규칙·snippet 고르는 법·캐시 배치는 [crates/hapax-cli/README.md](crates/hapax-cli/README.md) 에 있다.

## MCP: `hapax mcp`

같은 검색을 MCP 도구 하나(`search`)로 낸다. 에이전트 A/B 의 B 조건이 이 도구다(A 의 Read·Grep·Glob + `search`). W3 본실험의 B 는 상한 없는 서버(지금의 `--max-k 50`)였고, W4 의 B-k10 이 지금의 기본값이다.

```sh
claude mcp add-json hapax '{"type":"stdio","command":"/path/to/hapax","args":["mcp","--corpus","notes"],"alwaysLoad":true}'
```

서버 설정의 `"alwaysLoad": true` 는 Claude Code 가 시작할 때 이 서버의 연결을 기다리게 한다(5초 상한, Claude Code 문서 기준이고 직접 재지 않았다). `claude mcp add` 에는 이 선택지가 없다.

도구는 hit 를 10개까지 낸다(`--max-k` 기본 10: `k` 기본 10·최대 10). 예전처럼 상한 없이(`k` 기본 20·최대 50) 쓰려면 `args` 에 `--max-k 50` 을 더한다. 인자 없이 등록한 기존 설정도 바이너리를 올리면 10개가 된다. 에이전트가 `k` 를 11–50 으로 주면 오류나 알림 없이 10개를 받는다.

도구 설명 원문: "이 노트 폴더를 색인한 BM25 검색이다. 상위 k 개 hit 의 점수, 파일 경로, 줄 범위, 헤딩 경로, snippet 을 낸다."

결과 글은 `hapax search` 의 사람용 출력 그대로다. 인자·`--mcp-config` 예·오류 처리는 [crates/hapax-cli/README.md](crates/hapax-cli/README.md#mcp-서버-hapax-mcp) 에 있다.

## 평가 방법

|  | 공개 평가 | 비공개 평가 |
|---|---|---|
| 말뭉치 | [MIRACL](https://project-miracl.github.io/) 한국어, 패시지 1,486,752개 | 개인 마크다운 노트 |
| 질의·정답 | 사람 판정. train 868 질의(조정용), dev 213 질의(비교용) | 실제 검색 기록에서 복원한 정보 요구. LLM 이 판정하고 판정자 간 일치도를 함께 잰다 |
| 저장소에 넣는 것 | 매니페스트(URL·크기·sha256)만 | 집계 수치만 |

- **주지표**는 nDCG@10 과 Recall@20 이다(에이전트는 상위 20개를 읽는다). 보조 지표는 Recall@100, MRR@10, Success@20, judged@10 이다.
- **승격 규칙**: 새 방법은 세 조건을 모두 넘어야 채택한다.
  - 기준 대비 nDCG@10 개선의 95% CI 하한 > 0
  - Holm 보정 p < 0.05
  - Recall@20 비열등: 개선 CI 하한 > −0.02
- **통계**
  - paired bootstrap 95% CI(1만 회)와 sign-flip randomization test 를 쓴다. 질의가 16개 이하면 randomization test 를 전수로 한다.
  - Holm 보정은 지표마다 따로 한다. MDE 는 δ ≈ 2.80·σ_d/√n 이다(양측 5%, 검정력 80%).
  - 모든 비교가 같은 시드의 공통 난수를 쓴다. 그래서 숫자는 질의별 차이와 설정에만 달려 있다.

## 구성

```mermaid
flowchart LR
    D[("MIRACL-ko<br/>리비전·sha256 고정")]
    K["hapax-core<br/>분석 · fst · VByte · BM25 · oracle"]
    subgraph bench ["hapax-bench"]
        F["fetch"] --> I["index · core-index<br/>ws · M"] --> S["search · core-search"]
    end
    subgraph evaluation ["hapax-eval"]
        E["eval<br/>nDCG · Recall · MRR"]
        C["compare<br/>Δ · CI · Holm p"]
    end
    V{{"승격 판정"}}
    N[("노트 폴더")]
    H["hapax search<br/>신선도 확인 · snippet"]
    D --> F
    K --> I
    K --> H
    N --> H
    S -- "TREC run" --> E
    S -- "TREC run" --> C
    C --> V
```

| 경로 | 내용 |
|---|---|
| [`crates/hapax-eval`](crates/hapax-eval) | 평가기: TREC qrels·run, nDCG·Recall·MRR, paired bootstrap·randomization test·Holm, 승격 판정 |
| [`crates/hapax-core`](crates/hapax-core) | 엔진: 분석(ws·M·G·M-mixed), 단일 파일 역색인(fst 사전·VByte 포스팅·위치), TAAT BM25, 대조용 oracle, 노트 말뭉치 읽기(`corpus`) |
| [`crates/hapax-cli`](crates/hapax-cli) | 검색 CLI `hapax`: 이름으로 고른 말뭉치를 신선도 확인 뒤 검색, hit 마다 경로·줄 범위·헤딩·snippet. `hapax mcp` 는 같은 검색을 MCP 도구로 낸다 |
| [`crates/hapax-bench`](crates/hapax-bench) | 벤치: MIRACL-ko 받기·검증, tantivy BM25 베이스라인(ws·M), hapax 엔진 색인·검색·oracle 대조, CLI 지연 측정 |
| [`datasets/`](datasets) | 공개 데이터 매니페스트(URL·크기·sha256). 데이터 자체는 저장소에 넣지 않는다 |
| [`results/`](results) | 측정 기록: 수치, 해석, 재현 절차 |
| [`proofs/`](proofs) | Lean 4 + Mathlib 증명: BM25·BM25+·BM25F 의 성질(LB2 문턱, δ 조건(충분조건), 필드 바닥), nDCG ≤ 1, 가지치기 안전 조건. 정리와 코드·가설의 연결은 [proofs/README.md](proofs/README.md) |

## 로드맵

| 주 | 만드는 것 | 완료 판정 |
|---|---|---|
| 1 | `hapax-eval`, MIRACL-ko 적재, tantivy 베이스라인(어절·형태소), 비공개 노트 평가 파일럿 | 손계산 사례 일치, 베이스라인 nDCG@10 재현 ±0.005, 판정 신뢰도·MDE |
| 2 | 에이전트 A/B 파일럿(rg 만 vs rg + 검색 도구) 먼저, 그다음 역색인(fst 사전·VByte·위치) + BM25 + oracle + `hapax search` CLI | A/B 의 도달률·호출 수·토큰 Δ, oracle 과 top-k 100% 일치, CLI 1회 cold p95 < 1초 |
| 3 | 한국어 분석기 비교(어절·바이그램·형태소·RRF), 바뀐 파일을 질의 때 반영하는 오버레이, 여러 말뭉치 통계 합산 | 비교마다 Δ·95% CI |
| **4** ◀ | BM25F(+ BM25+), 에이전트 A/B 최종, held-out 평가셋 최종 비교 | 최종 후보 vs 베이스라인 Δ·CI, A/B Δ |

1주 차: 평가기 ✅ · MIRACL-ko 베이스라인 ✅ · 노트 평가 파일럿 ✅
2주 차: 에이전트 A/B 파일럿 ✅ · 역색인 + BM25 + oracle ✅ · `hapax search` CLI ✅
3주 차: 한국어 분석기 비교(G·M-mixed·RRF) ✅ · 노트 잠금셋 비교와 CLI 기본값 ✅ · 에이전트 A/B 본실험 ✅ · 오버레이·여러 말뭉치 통계 합산은 하지 않았다(바뀐 파일은 질의 때 증분 재색인으로 반영한다)
4주 차: BM25F·BM25+ MIRACL 비교 ✅ · 검색 결과 상한 A/B ✅ · held-out 평가셋 최종 비교(노트 잠금셋, 승격 없음) ✅

### 증명

순위 함수의 성질은 Lean 4 + Mathlib 로 증명해 [`proofs/`](proofs/README.md) 에 둔다. 예를 들면 BM25 가 아주 긴 문서에서 공리 LB2 를 어기기 시작하는 길이 문턱(`lb2_bm25_iff`), BM25+ 가 이를 고치는 δ 조건(충분조건, `lb2_bm25plus`), 그리고 D1 의 길이와 필드 가중치에 상관없는 δ 조건을 주는 포화 증분 상한(`sat_incr_le`)이다. 증명이 말하는 것은 측정으로 다시 확인한다.

## 개발

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

CI 가 PR 마다 같은 세 단계를 돌고, MSRV(1.89)로 `cargo check --workspace --all-targets` 도 한다. 기여할 때 지킬 것:

- 설계를 바꾸는 변경은 PR 본문에 근거(수치·측정)와 뒤집힐 조건을 적는다.
- "더 잘 찾는다"는 주장에는 `hapax-eval compare` 결과(Δ·CI·p·MDE)를 붙인다.
- 비공개 평가 자료(개인 노트와 그 질의·정답·질의별 결과·색인)는 `data/private/`(gitignore)와 저장소 밖 캐시에만 둔다.

## Acknowledgments

- [MIRACL](https://github.com/project-miracl/miracl): 한국어 평가 데이터(Apache-2.0)
- [tantivy](https://github.com/quickwit-oss/tantivy): 베이스라인 BM25 엔진. hapax 의 ws 분석은 그 기본 토크나이저와 같은 토큰 열을 낸다
- [fst](https://github.com/BurntSushi/fst): hapax 단어 사전
- [lindera](https://github.com/lindera/lindera) · [mecab-ko-dic](https://bitbucket.org/eunjeon/mecab-ko-dic): 한국어 형태소 분석
- [Lucene Nori](https://lucene.apache.org/core/9_12_0/analysis/nori/index.html): M 베이스라인이 따르는 분석 기본값(품사 제외·구두점 규칙)
- [Pyserini](https://github.com/castorini/pyserini): 외부 점검값([2CR](https://castorini.github.io/pyserini/2cr/miracl.html))

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <http://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

평가 데이터는 각 데이터의 라이선스를 따른다(MIRACL 은 Apache-2.0). 저장소에는 데이터 매니페스트만 있다.
