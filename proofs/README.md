# proofs

hapax 의 채점 식과 순위 규칙의 성질을 Lean 4 + Mathlib 로 증명한다. 정리마다 그것이 받치는 코드·시험, 또는 측정으로 다시 확인할 가설을 적었다.

| 파일 | 내용 |
|---|---|
| [`Hapax/Bm25.lean`](Hapax/Bm25.lean) | BM25·BM25+·BM25F 정의, 기본 성질, LB2 문턱, L1(포화 증분 상한), L2(필드 바닥) |
| [`Hapax/Ranking.lean`](Hapax/Ranking.lean) | nDCG ≤ 1, 가지치기 안전 조건과 반례 |
| [`Hapax.lean`](Hapax.lean) | 두 파일을 묶는 루트 |
| [`Axioms.lean`](Axioms.lean) | 핵심 정리의 `#print axioms`(라이브러리에 넣지 않는 검사용 파일) |

`sorry`·`admit`·새 `axiom` 은 없다. `Axioms.lean` 의 정리는 모두 표준 공리 `propext`·`Classical.choice`·`Quot.sound` 만 쓴다.

## 검사

Lean 툴체인은 [`lean-toolchain`](lean-toolchain)(`v4.33.0-rc2`), Mathlib 은 [`lakefile.toml`](lakefile.toml) 의 rev `51e6992e` 에 고정했다. [elan](https://github.com/leanprover/elan) 을 깔고 이 폴더에서:

```sh
lake exe cache get   # 빌드된 Mathlib 받기(수 GB)
lake build           # Hapax.Bm25, Hapax.Ranking
lake env lean Axioms.lean
```

- 두 정리 파일은 `import Mathlib` 만 하고 서로 가져오지 않는다. 그래서 같은 판의 Mathlib 이 빌드된 다른 Lake 프로젝트가 있으면, 그 프로젝트 폴더에서 `lake env lean <파일의 절대 경로>` 로 파일 하나씩 검사할 수 있다.
- 4 vCPU ARM64 에서 Mathlib 을 불러오는 데 RSS 약 6 GB 가 든다. 캐시가 데워진 뒤 `Bm25.lean` 은 42–147초(장비 부하에 따라), `Ranking.lean` 은 13–14초였다.
- Lean 은 CI 에 넣지 않았다. Rust 워크스페이스와 따로 돈다.

## 기호

| Lean | 뜻 | 코드 |
|---|---|---|
| `K k1 b avdl L` | `k1·(1 − b + b·L/avdl)` | `Bm25::norm` |
| `q k1 b avdl tf L` | `tf·(k1+1)/(tf + K)` | `Bm25::term_score` 의 괄호 안 |
| `qPlus δ …` | 단어가 있으면 `q + δ`, 없으면 0 | `Bm25Plus::term_score` 의 괄호 안 |
| `idf N df` | `ln(1 + (N − df + 0.5)/(df + 0.5))` | `Bm25::idf` |
| `Bn b avg len` | 필드 정규화 `(1 − b) + b·len/avg` | (BM25F, 아직 없음) |
| `sat k1 x` | 포화 `x·(k1+1)/(x + k1)` | (BM25F, 아직 없음) |
| `pseudoTf w bf avg len tf` | `Σ_{f : tf_f > 0} w_f·tf_f/B_f(d)` | (BM25F, 아직 없음) |
| `bm25fTerm`·`bm25fPlusTerm` | 단어 기여 `idf·sat(x)`, `idf·(sat(x) + δ)` | (BM25F, 아직 없음) |

BM25F 는 필드마다 길이를 정규화해 pseudo-tf 로 더한 뒤 포화를 한 번 씌운다. IDF 는 문서 단위 df 다. BM25F+ 의 δ 는 포화 밖에, 단어가 어느 필드에든 있을 때만 더한다. 필드가 하나이고 가중치가 1 이면 `q = sat(tf/Bn)` 이다(`q_eq_sat`).

## LB2

LB2(Lv·Zhai 2011)는 긴 문서를 지나치게 벌점 주지 말라는 조건이다. 두 단어 질의 Q = {q1, q2} 에서 두 단어의 IDF 가 같다고 둔다. c(t, D) 는 문서 D 에서 단어 t 의 횟수다.

- 가정: c(q2, D1) = c(q2, D2) = 0, c(q1, D1) > 0, c(q1, D2) > 0, S(Q, D1) = S(Q, D2).
- D1′ = D1 ∪ {q1} − {t1}, D2′ = D2 ∪ {q2} − {t2}. t1·t2 는 질의어가 아닌 단어라 길이는 그대로다.
- 결론: S(Q, D1′) < S(Q, D2′). 새 단어를 덮는 쪽이 같은 단어를 되풀이한 쪽보다 높아야 한다.

Lean 에서는 문서를 (q1 횟수, q2 횟수, 길이)로 적는다: D1 = (c1, 0, |D1|), D2 = (x, 0, |D2|).

- 2절 정리(`lb2_bm25_iff`·`lb2_bm25plus`)는 |D1| = avdl, c1 = 1 인 경우다. 논문의 식 (5)·(17)–(18) 도 이 경우에서 유도한다.
- 3절 정리(`lb2_bm25plus_uniform`·`lb2_bm25_worst_iff`)는 |D1| 과 c1 ≥ 1 을 모두 덮는다.

전제의 x 는 실수다. `lb2_premise_nonvacuous` 는 아무 |D1|·c1 > 0 에 대해 x = c1·Bn(|D2|)/Bn(|D1|) 로 동점인 D2 를 만든다(BM25·BM25+ 둘 다). tf 를 정수로 묶으면 대부분의 길이에서 점수가 정확히 같은 D2 가 없다.

## 정리

### BM25 기본 성질

| 정리 | 말하는 것 | 이어지는 곳 |
|---|---|---|
| `idf_nonneg`·`idf_pos` | 0 ≤ df ≤ N 이면 IDF ≥ 0, 실은 > 0 | `Bm25::idf`(앞에 `1 +` 를 붙인 꼴, 주석 "늘 양수"), I-8 의 "몫 > 0". `ln((N−df+0.5)/(df+0.5))` 는 df > N/2 에서 음수다 |
| `sat_strictMono` | tf 가 늘면 몫이 오른다 | I-8 의 "tf 를 늘리면 몫이 줄지 않는다"(`tests/scorer.rs`) |
| `sat_lt_bound` | 몫 `< k1 + 1`(k1 > 0) | I-8 의 위쪽 `몫 < c_t·idf·(k1+1+δ)`. 아래 "실수와 f64" 참고 |
| `sat_subadd` | `f(a + c) ≤ f(a) + f(c)` | 필드마다 따로 포화시켜 더하면 BM25F 보다 크거나 같다. BM25F 가 포화를 한 번만 하는 까닭이다 |
| `q_eq_sat` | `q = sat(tf/Bn)` | 필드 하나·가중치 1 인 BM25F 는 수식으로 BM25 와 같다 |

### LB2 문턱과 δ

| 정리 | 말하는 것 | 이어지는 곳 |
|---|---|---|
| `lb2_bm25_iff` | \|D1\| = avdl, c1 = 1 이면 BM25 는 \|D2\| < ((2k1+2)/(k1²b) + 1)·avdl 일 때만 LB2 를 지킨다 | Lv·Zhai(2011) 식 (5). 논문은 유도를 생략했다 |
| `lb2_threshold_1_2_0_75`·`lb2_threshold_0_9_0_4` | 그 문턱이 (1.2, 0.75) 에서 137/27 ≈ 5.07, (0.9, 0.4) 에서 1031/81 ≈ 12.73 배의 avdl | 엔진 기본값은 (0.9, 0.4) 다 |
| `lb2_bm25plus` | \|D1\| = avdl, c1 = 1 이면 BM25+ 는 δ ≥ k1/(k1+2) 일 때 모든 \|D2\| 에서 LB2 를 지킨다 | Lv·Zhai(2011) 식 (17)–(18). `Bm25Plus` |

### L1: 포화 증분의 고른 상한

`sat(x + a) − sat(x)` 는 pseudo-tf 가 x 인 단어에 a 를 더했을 때 몫이 느는 양이다. BM25F 에서 a 는 한 필드에 단어 하나를 더할 때 늘어나는 `w_f/B_f(d)` 다.

| 정리 | 말하는 것 |
|---|---|
| `sat_incr_le` | k1 > 0, a > 0, x ≥ a 이면 `sat(x + a) − sat(x) ≤ (k1+1)·(3 − 2√2)` |
| `sat_incr_eq` | 등호는 x = a = k1/√2 에서 성립한다. 상한을 더 줄일 수 없다 |
| `bm25plus_bound_le_uniform` | `k1/(k1+2) ≤ (k1+1)(3 − 2√2)`: a = x = 1(D1 이 평균 길이)을 넣으면 `lb2_bm25plus` 의 조건이 나온다 |
| `uniform_delta_values` | `(k1+1)(3 − 2√2)` 는 k1 0.9 에서 0.326, 1.2 에서 0.378, 1.5 에서 0.429 |
| `delta_one_suffices` | k1 ≤ 2 + 2√2 ≈ 4.83 이면 δ = 1 이 L1 의 조건을 채운다 |
| `q_succ_sub_le` | L1 을 BM25 몫에 쓴 꼴: c1 ≥ 1 이면 `q(c1 + 1, L) − q(c1, L) ≤ (k1+1)(3 − 2√2)` |
| `lb2_bm25plus_uniform` | δ ≥ (k1+1)(3 − 2√2) 이면 BM25+ 는 \|D1\|·\|D2\|·c1 ≥ 1 이 무엇이든 LB2 를 지킨다(충분조건) |
| `lb2_bm25fplus_same_field` | 같은 δ 조건이면 BM25F+ 문서 점수(`bm25fPlusScore`, 두 단어·같은 IDF)가 **같은 필드 안의** LB2 를 지킨다. D1 의 필드 길이·가중치·b_f, D2 의 q1·q2 tf 가 무엇이든 된다. 필드마다 길이는 그대로 둔다(빼는 단어는 더한 단어와 같은 필드에서) |

범위: `lb2_bm25fplus_same_field` 는 D1 에서 q1 을 더하는 필드에 q1 이 이미 있어야 한다(`1 ≤ tf_f`, 그래서 x ≥ a). 본문에만 있던 단어가 제목에 처음 나타나는 것처럼 필드를 넘는 증분은 x < a 일 수 있고, 증분이 `sat(a)` 까지 커진다. 이 경우는 명제 밖이다. 길이를 맞추려고 빼는 질의어 아닌 단어도 q1·q2 를 더한 필드에서 빼야 한다. 다른 필드에서 빼면 그 필드들의 B_f 가 바뀌어 역시 명제 밖이다. 가중치가 그렇게 하라고 설계된 것이라 LB2 위반으로 보지 않는다.

**D1 길이를 최악으로 잡은 BM25 문턱.** L1 을 BM25 에 쓰면 LB2 가 모든 |D1|·c1 ≥ 1 에서 성립하는 |D2| 의 범위가 정확히 나온다. 최악의 D1 은 c1 = 1 이다.

| 정리 | 말하는 것 |
|---|---|
| `lb2_bm25_worst_iff` | k1·(1 − b) < √2 이면: 모든 \|D1\|·c1 ≥ 1 과 점수가 같은 모든 D2 에서 LB2 가 성립한다 ↔ \|D2\| < T·avdl, T = ((2 + 2√2)/k1 − (1 − b))/b |
| `lb2_worst_values` | T 는 (0.9, 0.4) 에서 11.91–11.92, (1.2, 0.75) 에서 5.03–5.04 |
| `lb2_worst_feasible` | 두 기본값 모두 k1·(1 − b) < √2 를 채운다 |

등호를 내는 |D1| 은 `Bn = √2/k1` 인 길이다. k1·(1 − b) ≥ √2 이면 그런 길이가 없다. 그때 최악의 증분은 L1 의 상한보다 작아 문턱이 더 클 것이지만, 이 정리는 그 경우를 다루지 않는다. |D1| = avdl 문턱(12.73, 5.07)보다 조금 낮은 까닭은, D1 이 평균 길이가 아닐 때 q1 하나를 더한 증분이 평균 길이일 때보다 클 수 있기 때문이다(두 기본값에서 최악의 D1 은 평균보다 길다).

### L2: BM25F 필드 바닥

| 정리 | 말하는 것 |
|---|---|
| `bm25f_field_floor` | 단어가 필드 f 에 있으면 BM25F 단어 기여 ≥ `idf·sat(w_f·tf_f/B_f(d))`. 하한은 필드 f 의 값만 쓰므로 다른 필드의 길이에 달려 있지 않다 |
| `bm25fPlus_field_floor` | BM25F+ 판: 하한에 δ 가 더해진다 |

### 순위 지표와 가지치기

순서 규칙은 엔진과 같다: 점수 내림차순, 동점은 docid 오름차순(`Beats`).

| 정리 | 말하는 것 | 이어지는 곳 |
|---|---|---|
| `dcg_le_ideal`·`ndcg_le_one` | 이득을 내림차순으로 놓은 순서가 어떤 배치보다 DCG 가 크거나 같다. 그래서 nDCG ≤ 1 | `hapax-eval` 의 nDCG(이상적 순서의 DCG@k 로 나눈다). @k 는 k 위의 할인을 0 으로 둔 것이라 그대로 덮인다 |
| `prune_strict` | 점수 상한 `ub(d) < θ`(θ 는 이미 본 k 개의 최저 점수 이하)이면 d 는 상위 k 가 아니다 | MaxScore·WAND 류 건너뛰기의 안전 조건 |
| `prune_daat` | 이미 본 문서가 모두 d 보다 docid 가 작으면(docid 오름차순 순회) `ub(d) ≤ θ` 로 잘라도 안전하다 | 같은 곳. 순회 순서가 동점 규칙을 대신한다 |
| `prune_nonstrict_unsafe` | 반례: 순서 보장 없이 `≤` 로 자르면 동점이고 docid 가 더 작은 문서를 상위 1 에서 빠뜨린다 | 같은 곳 |

엔진은 아직 가지치기 없이 모든 포스팅을 채점한다(`search.rs`). 가지치기를 넣을 때 비교 연산(`<` 또는 `≤`)은 순회 순서와 함께 정하고, 결과는 지금처럼 oracle 과 (docid, 점수 비트)까지 대조한다.

## 가설과의 연결

증명은 측정할 예측으로 이어질 때 쓸모가 있다. 아래 예측은 BM25F 평가에서 잰다.

- **δ = 1 (L1).** `lb2_bm25fplus_same_field` 와 `delta_one_suffices` 에 따르면, k1 ≤ 4.83 이면(기본값 0.9 포함) δ = 1 은 조정으로 고른 필드 가중치·b_f 가 무엇이든 같은 필드 안의 LB2 를 지킨다. 예측(H1′): 긴 문서 층에서 BM25F+ − BM25F ≥ 0, 층 밖에서는 차이가 없다.
- **필드 바닥 (L2).** 질의어가 제목·헤딩 같은 짧은 필드에 있으면 본문이 아무리 길어도 기여가 그 필드만으로 정해지는 하한 아래로 내려가지 않는다. 예측(H5): 긴 문서 층에서 BM25F − BM25 의 이득은 정답 문서의 짧은 필드에 질의어가 있는 질의에 몰리고, BM25F+ − BM25F 의 이득은 그렇지 않은 질의에 몰린다.
- **문턱 (LB2).** BM25 (0.9, 0.4) 가 LB2 를 어기는 길이는 D1 이 평균 길이면 12.73×avdl, D1 길이를 최악으로 잡으면 11.9×avdl 위다. 그보다 짧은 문서에서는 BM25+ 의 이득이 작을 것으로 본다.

## 실수와 f64

정리는 모두 실수 위의 명제다. 엔진의 점수는 f64 이고 연산 순서를 `Bm25`·`Bm25Plus` 의 함수에 고정했다(`crates/hapax-core/src/search.rs`). 둘이 갈리는 곳은 경계다.

- `sat_lt_bound` 는 k1 > 0 이면 몫 `< k1 + 1` 이라고 말한다. f64 에서는 norm 이 tf 에 비해 아주 작으면(norm = k1·B 가 tf·2⁻⁵³ 쯤 아래, 예: k1 1e-20) `tf + norm` 이 tf 로 반올림되어, 몫이 `k1 + 1` 과 같거나 끝자리 하나만큼 넘을 수 있다.
- 그래서 엄격한 부등식을 보는 코드 시험(`crates/hapax-core/tests/scorer.rs`, I-8)은 반올림이 닿지 않는 k1 ≥ 0.1 범위에서 돈다. `Bm25::new` 는 0 < k1 < 0.1 도 받는다.
- BM25+ 의 아래쪽(`몫 > c_t·idf·δ`)도 실수에서는 엄격하지만, f64 에서는 q 가 δ 에 비해 아주 작으면 `q + δ` 가 δ 로 반올림되어 등호가 된다.
- LB2 문턱·L1·L2 는 실수 위의 크기 비교다. f64 점수가 문턱 바로 근처에서 같은 방향으로 갈리는지는 증명하지 않았다.
- 엔진과 oracle 의 일치는 증명이 아니라 시험(I-6, (docid, 점수 비트))으로 본다.

## 출처

- Y. Lv, C. Zhai. Lower-bounding term frequency normalization. CIKM 2011. 식 (5), (17), (18).
- H. Fang, T. Tao, C. Zhai. A formal study of information retrieval heuristics. SIGIR 2004(제약 이름 TFC1).
- S. Robertson, H. Zaragoza, M. Taylor. Simple BM25 extension to multiple weighted fields. CIKM 2004(BM25F).
