# W1 — MIRACL-ko 기준선

측정 2026-12-08 · 4 vCPU ARM64(Neoverse-V1), 메모리 15 GiB, rustc 1.100.0 · 시간은 모두 1회 측정이다.

이 문서는 hapax 가 앞으로 이겨야 할 기준선의 숫자와, 그 숫자로 무엇을 정했는지 적는다.

## 데이터

- MIRACL v1.0 한국어. 패시지 1,486,752개, train 868 질의(조정용), dev 213 질의(비교용). 모든 dev 질의에 정답이 있다.
- 받는 파일 7개의 크기·sha256 과 리비전을 고정한 URL 은 [`datasets/miracl-ko.tsv`](../datasets/miracl-ko.tsv) 에 있다(Hugging Face `miracl/miracl-corpus`·`miracl/miracl`, Apache-2.0).
- 문서 본문은 `title + "\n" + text` 다.

## 기준선 두 팔

| 팔 | 분석 |
|---|---|
| ws | tantivy 기본 토크나이저: 영숫자 경계로 자르고 40바이트 넘는 토큰을 버린 뒤 소문자로. 한국어는 어절 단위가 된다 |
| M | lindera 7.3 + ko-dic(mecab-ko-dic 2.1.1). Nori 처럼 복합어·활용형을 분해하고(discard), Nori 기본 품사 30개와 구두점(SF·SY)을 버리고, 소문자로 |

두 팔 모두 tantivy 0.27 BM25(k1 1.2, b 0.75 고정)다. 질의는 분석 뒤 단어를 SHOULD 로 묶는다(중복 단어 유지).
예: `형태소 분석기는 검색을 어떻게 돕나요?` → M 은 `형태 소 분석 기 검색 돕`, ws 는 어절 그대로다.

## 정확도

| 분할 | 팔 | nDCG@10 | Recall@20 | Recall@100 | MRR@10 | Success@20 | judged@10 |
|---|---|---|---|---|---|---|---|
| dev | ws | 0.2627 | 0.3323 | 0.4329 | 0.3009 | 0.4554 | 0.1545 |
| dev | M | **0.4202** | 0.6205 | 0.8268 | 0.4337 | 0.7746 | 0.3376 |
| train | ws | 0.2683 | 0.3481 | 0.4607 | 0.2969 | 0.4562 | 0.1729 |
| train | M | **0.4350** | 0.6204 | 0.7830 | 0.4737 | 0.7512 | 0.3462 |

- W1 완료 조건(기준선 nDCG@10 재현 ±0.005)을 채운다. 설계 단계 탐색 실험의 값과 네 칸 모두 0.0004 안에서 같다.
- ws 는 어떤 문서도 맞히지 못한 질의가 dev 1개, train 7개다. 이 질의들은 모든 지표 0점으로 평균에 들어간다.

외부 점검값: Pyserini 의 MIRACL 재현 표([2CR](https://castorini.github.io/pyserini/2cr/miracl.html), Lucene Nori 분석기, `--language ko --bm25`)에서 ko dev BM25 는 nDCG@10 0.453, Recall@100 0.858 이다.
M 은 각각 0.033, 0.031 낮다. 원인 후보는 두 가지인데 지금은 가를 수 없다.

1. BM25 매개변수가 다르다. Pyserini 기본은 k1 0.9, b 0.4 이고 tantivy 는 1.2, 0.75 로 고정이다.
2. 분석기가 다르다. 사전 판이 다르고, Nori 는 한자를 한글 독음으로 바꾸는 단계가 더 있다.

2주 차 hapax BM25 는 k1·b 를 바꿀 수 있으니, 그때 같은 분석 결과에서 매개변수만 바꿔 1번의 몫을 잰다.

## M 대 ws 쌍대 비교

`hapax-eval compare`(bootstrap 1만 회, 시드 20261208)의 결과다. Δ = M − ws.

| 분할 | 지표 | Δ | 95% CI | σ_d | 검출 한계 |
|---|---|---|---|---|---|
| dev (n 213) | nDCG@10 | +0.1576 | [+0.1164, +0.1990] | 0.3103 | 0.0596 |
| dev | Recall@20 | +0.2882 | [+0.2333, +0.3433] | 0.4171 | 0.0801 |
| dev | Recall@100 | +0.3938 | [+0.3367, +0.4515] | 0.4293 | 0.0824 |
| train (n 868) | nDCG@10 | +0.1666 | [+0.1445, +0.1896] | 0.3399 | 0.0323 |
| train | Recall@20 | +0.2724 | [+0.2429, +0.3014] | 0.4411 | 0.0419 |

무작위화 p 는 모두 0.0001(1만 회 중 극단 0회)이고, 승격 규칙으로도 M 이 승격이다.

M 이 이기는 몫은 대부분 아예 못 찾던 질의를 찾는 데서 온다. 질의별로 보면 다음과 같다.

| 분할 | nDCG@10 = 0 인 질의 (ws → M) | Recall@100 = 0 인 질의 (ws → M) | M 이 나음 / 못함 / 같음 |
|---|---|---|---|
| dev | 60.1% → 31.5% | 41.3% → 8.9% | 94 / 24 / 95 |
| train | 60.6% → 33.5% | 39.9% → 12.3% | 383 / 82 / 403 |

이 숫자로 정한 것:

- **실질 기준선은 M 이다.** ws 와 견주면 hapax 의 개선이 0.16 가까이 부풀려진다.
- **개선의 여지는 상위 10위 안이다.** M 은 dev 질의의 91%에서 정답을 100위 안에 넣지만, 31.5%에서는 10위 안에 하나도 없다.
- **검출 한계는 비교마다 다시 본다.** σ_d 는 두 시스템이 얼마나 다른지에 달려 있다. 이렇게 먼 두 시스템에서는 dev 의 한계가 0.06 이고, 비슷한 변형끼리는 σ_d 가 작아 한계도 내려간다. 비교마다 `compare` 의 `mde` 열을 함께 적는다.

## 비용

| 팔 | 색인 크기 | 문서 분석 | 색인 쓰기 | 질의당 단어 (dev / train) | 질의 지연 p50 / p95 (dev) |
|---|---|---|---|---|---|
| ws | 224,370,588 B | — (색인 안에서) | 32.5 s | 4.90 / 5.14 | 0.49 / 2.14 ms |
| M | 120,863,065 B | 117.1 s | 12.4 s | 5.97 / 6.21 | 2.76 / 8.98 ms |

- 색인 쓰기는 4 스레드다. 말뭉치 적재(gzip 풀기·JSON 읽기) 약 6초는 뺐다.
- 질의 지연은 단일 스레드에서 질의 분석·검색·docid 회수를 합친 시간이다. 프로세스 시작·색인 열기·사전 적재는 뺐고, 색인 직후라 색인 파일이 OS 페이지 캐시에 올라 있는 상태다. M 에는 질의 형태소 분석이 들어 있다.
- M 색인이 ws 의 54% 크기다. 어절이 형태소로 접혀 어휘가 줄고, 조사·어미 토큰을 버리기 때문이다.

## 재현

```sh
cargo build --release -p hapax-eval -p hapax-bench
B=target/release
$B/hapax-bench fetch                        # ~/.cache/hapax/miracl-ko (≈ 216 MiB, sha256 대조)
$B/hapax-bench index --arm ws
$B/hapax-bench index --arm m
for split in dev train; do
  $B/hapax-bench search --arm ws --split $split
  $B/hapax-bench search --arm m --split $split
done
R=~/.cache/hapax/runs; Q=~/.cache/hapax/miracl-ko/qrels
$B/hapax-eval eval --qrels $Q/dev.tsv --run $R/miracl-ko-dev-ws.run --run $R/miracl-ko-dev-m.run
$B/hapax-eval compare --qrels $Q/dev.tsv --base $R/miracl-ko-dev-ws.run --run $R/miracl-ko-dev-m.run \
  -m ndcg@10 -m recall@20 -m recall@100 -m mrr@10
```

캐시 위치는 `--cache` 또는 `HAPAX_CACHE` 로 바꾼다.
