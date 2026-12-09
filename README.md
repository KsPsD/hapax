# hapax

평문(plain text)을 어떻게 색인하면 더 잘, 더 빨리 찾는지 파고드는 Rust 검색 엔진.

> *hapax legomenon* — 말뭉치에 딱 한 번 나오는 단어. 드문 단어일수록 정보량이 크다(IDF의 직관).

## 상태

4주 계획의 1주 차(평가 장치)를 하고 있다. 평가기 `hapax-eval` 을 만들었고, MIRACL-ko 에서 tantivy 기준선 두 팔(어절·형태소)을 새 코드로 다시 내 설계 단계 탐색값과 ±0.005 안에서 맞췄다([결과](results/w1-miracl-baselines.md)). 외부 값(Pyserini Nori BM25)보다 0.03 낮은 몫은 2주 차에 BM25 매개변수와 분석기로 가른다. 엔진 코드는 2주 차부터 들어온다.

| 주 | 만드는 것 | 완료 판정 |
|---|---|---|
| 1 | `hapax-eval`, MIRACL-ko 적재, tantivy 기준선(어절·형태소) | 손계산 사례 일치, 기준선 nDCG@10 재현 ±0.005 |
| 2 | 역색인(fst 사전·VByte·위치) + BM25 + oracle + `hapax search` CLI | oracle 과 top-k 100% 일치, CLI 1회 cold p95 < 1초 |
| 3 | 한국어 분석기 비교(어절·바이그램·형태소·RRF), 바뀐 파일을 질의 때 반영하는 오버레이, 여러 말뭉치 통계 합산 | 비교마다 Δ·95% CI |
| 4 | BM25F(+ BM25+), 에이전트 A/B, 잠금 평가셋 최종 비교 | 최종 후보 대 tantivy+형태소 Δ·CI |

## 무엇으로 재나

"더 잘 찾는다"는 고정된 질의·정답 세트의 숫자로만 말한다.

- **공개 평가**: [MIRACL](https://github.com/project-miracl/miracl) 한국어 — 패시지 1,486,752개, train 868 질의(조정용)·dev 213 질의(비교용). 데이터는 저장소에 넣지 않는다.
- **비공개 평가**: 개인 마크다운 노트 말뭉치. 질의·정답·질의별 결과는 저장소 밖에만 두고 집계 수치만 공개한다.
- **지표**: nDCG@10 과 Recall@20 이 주지표다(에이전트는 상위 20개를 읽는다). 보조로 Recall@100·MRR@10·Success@20·judged@10.
- **승격 규칙**: 기준 대비 nDCG@10 개선의 95% CI 하한 > 0 이고 Holm 보정 p < 0.05, Recall@20 은 비열등(개선 CI 하한 > −0.02).
- **정확성**: 지표는 손으로 계산한 사례와 맞춘다. 엔진은 압축 없이 직접 계산한 oracle 과 top-k 가 100% 같아야 한다.

## hapax-eval

TREC 형식 qrels(`qid iter docid grade`)와 run(`qid Q0 docid rank score tag`)을 받는다.

```sh
cargo run -p hapax-eval --release -- eval --qrels qrels.tsv --run a.run --run b.run
cargo run -p hapax-eval --release -- compare --qrels qrels.tsv --base a.run --run b.run
```

- `eval` 은 run 마다 지표 평균을 낸다. `--per-query` 로 질의별 값을 TSV 로 남긴다.
- `compare` 는 질의별 차이로 Δ, 쌍대 bootstrap 95% CI(1만 회), 부호 뒤집기 무작위화 검정 p(질의 16개 이하면 전수), Holm 보정 p(지표마다 run 묶음, 묶음 크기는 `m` 열), 차이의 표준편차 σ_d, 검출 한계 δ ≈ 2.80·σ_d/√n(양측 5%, 검정력 80%)을 내고 승격 규칙으로 판정한다.
- 난수는 공통 난수다. 모든 비교가 설정 시드 하나에서 같은 bootstrap 재표집과 같은 부호 패턴을 쓴다. 그래서 숫자는 질의별 차이와 설정에만 달려 있다: 인자 순서나 파일 이름을 바꿔도 같고, bootstrap 횟수를 바꾸면 CI 는 달라져도 p 는 그대로다. 난수열은 플랫폼과 무관하지만, 지표가 `log2` 를 거치므로 비트 단위 재현은 같은 플랫폼·툴체인에서만 보장한다.
- 판정이 경계에 있으면(CI 하한이 0 근처, p 가 α 근처) 시드를 바꿔 다시 돌리지 말고 `--bootstrap`·`--permutations` 를 늘려 몬테카를로 오차를 줄인다. 시드를 바꿔 가며 고르는 것 자체가 다중 검정이다.
- run 이름은 파일 이름에서 확장자를 뗀 것이다. 기준과 run 들의 이름이 겹치면, 다른 qrels 로 만든 평가끼리 비교하면, 평가 질의가 0개면, 설정이 범위 밖이면(`--margin` 은 [0, 1)) 오류로 멈춘다. 같은 지표를 두 번 주면 CLI 는 하나로 합치고, 라이브러리 `compare` 는 오류로 멈춘다.

trec_eval 과 다른 점과 같은 점:

- run 은 여섯 필드(`qid Q0 docid rank score tag`)만 받고, rank 순서 그대로 평가한다(rank 가 같으면 파일 순서). trec_eval 은 점수로 다시 정렬하고 동점을 docid 역순으로 푸는데, 동점을 어떻게 푸는지도 시스템 출력의 일부라 hapax 는 그러지 않는다. rank 가 겹치거나, rank 는 다른데 score 가 같거나(trec_eval 이 docid 로 다시 정렬하는 곳), rank 순서와 score 순서가 어긋나는 질의는 개수를 알린다.
- run 에 없는 질의는 모든 지표 0점으로 평균에 넣는다(trec_eval `-c` 와 같다). 정답이 하나도 없는 질의는 평가에서 빼고 개수를 알린다.
- 한 질의 안 docid 중복, 같은 판정의 등급 충돌은 오류로 멈춘다. 파일 첫 줄의 UTF-8 BOM 은 벗긴다.

## hapax-bench

공개 벤치마크를 받고 tantivy 기준선으로 TREC run 을 만든다.

```sh
cargo run -p hapax-bench --release -- fetch                         # MIRACL-ko 받기, 크기·sha256 대조
cargo run -p hapax-bench --release -- index --arm m                 # 기준선 색인(ws | m)
cargo run -p hapax-bench --release -- search --arm m --split dev    # TREC run
```

- 데이터·색인·run 은 저장소 밖 캐시(`--cache` → `$HAPAX_CACHE` → `$XDG_CACHE_HOME/hapax` → `~/.cache/hapax`)에 둔다. 받기는 `curl` 을 쓴다.
- 색인은 쓰기 스레드 하나·세그먼트 하나로 만들어 빌드마다 같다(점수와 동점 순서까지, 같은 `--k` 에서). `--threads` 는 형태소 분석 스레드 수다.
- 색인 폴더에 만든 조건(팔, 분석 지문, 말뭉치 지문)을 적고 `search` 가 지금 코드와 대조해, 다르면 오류로 멈춘다. 분석 지문은 분석 규칙 상수(정지 품사·구두점 범주 등), 스키마, Cargo.lock 의 tantivy·lindera 판, 탐침 문장의 분석 결과, 분석 코드 개정 번호를 해시한다. 말뭉치 지문은 파일 sha256 과 문서 구성 규칙을 해시한다. 분석 코드의 논리만 바뀌고 이 값들이 모두 그대로인 변화는 잡지 못한다. 그런 변경은 개정 번호를 올린다.
- M 팔의 형태소 사전(mecab-ko-dic 2.1.1)은 lindera 가 빌드 때 받아 바이너리에 넣는다(sha256 고정). 그래서 첫 빌드에 네트워크가 필요하다.
- 두 팔의 정의·결과·재현 절차는 [results/w1-miracl-baselines.md](results/w1-miracl-baselines.md) 에 있다.

## 증명

순위 함수의 성질(예: BM25 가 아주 긴 문서에서 공리 LB2 를 어기는 길이 문턱, BM25+ 가 그것을 고치는 δ 의 하한)은 Lean 4 + Mathlib 로 증명해 `proofs/` 에 둔다(3주 차부터). 증명이 말하는 것은 측정으로 다시 확인한다.
