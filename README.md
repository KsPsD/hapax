# hapax

평문(plain text)을 어떻게 색인하면 더 잘, 더 빨리 찾는지 파고드는 Rust 검색 엔진.

> *hapax legomenon* — 말뭉치에 딱 한 번 나오는 단어. 드문 단어일수록 정보량이 크다(IDF의 직관).

## 상태

설계를 마치고 4주 계획의 1주 차(평가 장치)를 하고 있다. 엔진 코드는 2주 차부터 들어온다.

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
- `compare` 는 질의별 차이로 Δ, 쌍대 bootstrap 95% CI(1만 회), 부호 뒤집기 무작위화 검정 p(질의 16개 이하면 전수), Holm 보정 p, 차이의 표준편차 σ_d, 검출 한계 δ ≈ 2.80·σ_d/√n(양측 5%, 검정력 80%)을 내고 승격 규칙으로 판정한다. 난수는 시드를 고정해서, 입력과 인자 순서가 같으면 같은 숫자가 나온다.

trec_eval 과 다른 점과 같은 점:

- run 은 rank 순서 그대로 평가한다. trec_eval 은 점수로 다시 정렬하고 동점을 docid 역순으로 푸는데, 동점을 어떻게 푸는지도 시스템 출력의 일부라 hapax 는 그러지 않는다.
- run 에 없는 질의는 모든 지표 0점으로 평균에 넣는다(trec_eval `-c` 와 같다). 정답이 하나도 없는 질의는 평가에서 빼고 개수를 알린다.
- 한 질의 안 docid 중복, 같은 판정의 등급 충돌은 오류로 멈춘다.

## 증명

순위 함수의 성질(예: BM25 가 아주 긴 문서에서 공리 LB2 를 어기는 길이 문턱, BM25+ 가 그것을 고치는 δ 의 하한)은 Lean 4 + Mathlib 로 증명해 `proofs/` 에 둔다(3주 차부터). 증명이 말하는 것은 측정으로 다시 확인한다.
