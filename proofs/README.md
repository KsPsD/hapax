# proofs

hapax 의 채점 식과 순위 규칙의 성질을 Lean 4 + Mathlib 로 증명한다. 정리마다 그것이 받치는 코드·시험, 또는 측정으로 다시 확인할 가설을 적었다.

| 파일 | 내용 |
|---|---|
| [`Hapax/Bm25.lean`](Hapax/Bm25.lean) | BM25·BM25+·BM25F 정의, 기본 성질, LB2 문턱, L1(포화 증분 상한), L2(필드 바닥) |
| [`Hapax/Ranking.lean`](Hapax/Ranking.lean) | nDCG ≤ 1, 가지치기 안전 조건과 반례 |
| [`Hapax/Float.lean`](Hapax/Float.lean) | f64 반올림 모형, 덧셈 나무의 합 오차, 단어 몫의 꼭짓점 상한, 여유 2⁻⁴⁰ 의 충분성 |
| [`Hapax.lean`](Hapax.lean) | 세 파일을 묶는 루트 |
| [`Axioms.lean`](Axioms.lean) | 핵심 정리의 `#print axioms`(라이브러리에 넣지 않는 검사용 파일) |

`sorry`·`admit`·새 `axiom` 은 없다. `Axioms.lean` 의 정리는 모두 표준 공리 `propext`·`Classical.choice`·`Quot.sound` 만 쓴다.

## 검사

Lean 툴체인은 [`lean-toolchain`](lean-toolchain)(`v4.33.0-rc2`), Mathlib 은 [`lakefile.toml`](lakefile.toml) 의 rev `51e6992e` 에 고정했다. [elan](https://github.com/leanprover/elan) 을 깔고 이 폴더에서:

```sh
lake exe cache get   # 빌드된 Mathlib 받기(수 GB)
lake build           # Hapax.Bm25, Hapax.Ranking, Hapax.Float
lake env lean Axioms.lean
```

- 세 정리 파일은 `import Mathlib` 만 하고 서로 가져오지 않는다. 그래서 같은 판의 Mathlib 이 빌드된 다른 Lake 프로젝트가 있으면, 그 프로젝트 폴더에서 `lake env lean <파일의 절대 경로>` 로 파일 하나씩 검사할 수 있다.
- 4 vCPU ARM64 에서 Mathlib 을 불러오는 데 RSS 약 6 GB 가 든다. 캐시가 데워진 뒤 `Bm25.lean` 은 42–147초(장비 부하에 따라), `Ranking.lean` 은 13–14초, `Float.lean` 은 8초(혼자 돌 때)였다.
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

범위: `lb2_bm25fplus_same_field` 는 D1 에서 q1 을 더하는 필드에 q1 이 이미 있어야 한다(`1 ≤ tf_f`, 그래서 x ≥ a). 본문에만 있던 단어가 제목에 처음 나타나는 것처럼 필드를 넘는 증분은 x < a 일 수 있고, 증분이 `sat(a)` 까지 커진다. 이 경우는 명제 밖이다. 가중치가 그렇게 하라고 설계된 것이라 LB2 위반으로 보지 않는다. 길이를 맞추려고 빼는 질의어 아닌 단어도 q1·q2 를 더한 필드에서 빼야 한다. 다른 필드에서 빼면 그 필드들의 B_f 가 바뀌어 역시 명제 밖이다.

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

엔진은 아직 가지치기 없이 모든 포스팅을 채점한다(`search.rs`). 비교 연산은 `search/bounds.rs` 의 `Threshold` 가 θ 의 출처로 고른다: 이 DAAT 순회의 힙에서 온 θ 는 `Daat`(`≤`, `prune_daat`), 순회 밖에서 온 θ 는 `External`(`<`, `prune_strict`). `prune_strict` 의 가정 `hθ` 는 같은 점수 함수 s 의 값 k 개를 요구하므로, `External` 의 θ 는 같은 채점·같은 통계(N·df·avgdl)로 같은 문서 집합에서 낸 실제 최종 점수 k 개의 최저값 이하여야 한다(미리 채운 θ, 같은 전역 통계로 돈 다른 세그먼트·오버레이). RRF 의 다른 팔이나 다른 말뭉치의 점수는 단위가 달라 θ 가 될 수 없다. θ 가 유한하지 않으면 자르지 않는다. 두 정리의 가정 `hub : ∀ x, s x ≤ ub x` 를 f64 에서 세우는 것은 아래 "f64 반올림과 가지치기 상한" 이다. 결과는 지금처럼 oracle 과 (docid, 점수 비트)까지 대조한다.

### f64 반올림과 가지치기 상한

`Float.lean`. 반올림 모형 `Rnd u`(아래 "실수와 f64" 의 A1–A2) 아래의 명제다. `flNorm_mono` 만은 `Rnd` 를 받지 않고 아무 단조 함수 `r` 에 대해 선다(A2 만 쓴다). ρ = (1 + u)/(1 − u), f64 는 u = 2⁻⁵³ 이다.

| 정리 | 말하는 것 | 이어지는 곳 |
|---|---|---|
| `STree.fl_le`·`STree.fl_ge` | 음 아닌 잎을 **아무 이진 나무 꼴·아무 순서**로 더한 f64 합은 `(1 − u)^(잎−1)·Σ` 이상, `(1 + u)^(잎−1)·Σ` 이하다(`STree.length_leaves`: 잎 = 덧셈 + 1) | 가지치기 비교의 합(미리 더한 비필수 상한 누적 + 필수 부분합 등)은 질의 순서가 아닐 수 있다 |
| `Rnd.flSum_le`·`Rnd.flSum_ge` | 0 에서 시작하는 왼쪽 접기(n 개)는 `(1 ± u)^n·Σ` 사이다. `r(0 + x) = x` 를 가정하지 않아 0 + x 도 한 번으로 센다 | 엔진의 최종 점수: `*slot += score`(누적기 0.0 부터, 질의 순서) |
| `q_corner_le` | 실수에서 0 < tf ≤ T, 0 ≤ M ≤ n 이면 `tf·a/(tf + n) ≤ T·a/(T + M)` | 블록의 (max tf, min norm) 꼭짓점. 둘은 다른 문서에서 올 수 있다 |
| `Rnd.flTerm_le_corner` | f64 BM25 몫(연산 순서 그대로) ≤ ρ⁴ × 꼭짓점에서 같은 함수로 계산한 몫 | `Bounds::corner` = `term_score(w, T, norm(M_dl))`. f64 몫은 tf 에 단조가 아니라(분자·분모를 함께 반올림) 꼭짓점 몫이 실제 몫보다 작을 수 있다 |
| `Rnd.flTermPlus_le_corner` | BM25+ 판. 덧셈 하나가 더 있어 ρ⁵ | `Bm25Plus::term_score`, δ 는 질의 때 넣는 같은 값 |
| `flNorm_mono` | norm 은 dl 에 단조다. 반올림 `r` 에는 `Monotone r` 만 요구한다 — 실제 f64 반올림(서브노멀 포함)에 그대로 쓴다. b·k1 이 서브노멀이어도 맞는다 | min dl 의 norm ≤ 블록 안 모든 문서의 norm(`Bm25::norm`) |
| `sum_dom` | 문서에 있는 단어의 몫이 상한 나무의 서로 다른 잎에 하나씩 `s ≤ c·v` 로 지배되면 `Σ s ≤ c·Σ 잎`. 나무에는 다른 잎이 더 있어도 되고 순서도 아무렇다 | 잎은 실제 몫(지배 그대로), 꼭짓점 상한(e = 4·5), 짧은 목록의 실제 최댓값(`Bounds::exact_max`, 지배 그대로) |
| `score_le_upper` | 최종 점수(왼쪽 접기) ≤ `r(B·m)`. B 는 상한 나무의 f64 합. 조건: 두 쪽의 덧셈 수가 n 이하, 단어별 지배의 지수 e, `ρ^(n+e) ≤ m·(1 − u)` | `bounds::upper(B)` = `B * (1 + 2⁻⁴⁰)` |
| `rho_pow_le_margin`·`margin_suffices` | N ≤ 1040 이면 `ρ^N ≤ (1 + 2⁻⁴⁰)(1 − 2⁻⁵³)`. 그래서 n ≤ 1024, e ≤ 16 이면 여유가 덮는다. 증명은 `ρ^N·(1 − u)^(2N) ≤ 1` 과 Bernoulli 부등식 | `bounds::MARGIN = 2⁻⁴⁰`, `bounds::MAX_PRUNE_TERMS = 1024`(넘으면 전수) |
| `score_le_upper_f64` | u = 2⁻⁵³, m = 1 + 2⁻⁴⁰, n + e ≤ 1040 에서 최종 점수 ≤ `r(B·m)` | `ub(d) := upper(B)` 가 `prune_daat`·`prune_strict` 의 `hub` 를 채운다 |
| `Rnd.exact` | `r = id` 도 `Rnd u` 다 | 모형의 가정이 모순이 아니다(정리가 빈 말이 아니다) |

지수 셈(최종 점수와 상한 합의 덧셈 수 n, 단어 몫의 지수 e):

- 최종 점수: 문서에 있는 질의 단어 수만큼 더한다(0.0 + x 포함). 질의 단어(묶은 뒤) ≤ 1024 이면 ≤ 1024.
- 상한 합: 잎이 단어마다 하나 이하이고 0.0 시작이 하나면 덧셈 ≤ 단어 수 ≤ 1024. 0.0 에서 시작하는 부분합이 더 있으면 하나마다 1 을 더한다.
- e: BM25 4, BM25+ 5. n + e ≤ 1029 라 `rho_pow_le_margin` 의 1040 안이다. 0.0 시작을 열한 개 더 넣어도 된다.

## 가설과의 연결

증명은 측정할 예측으로 이어질 때 쓸모가 있다. 아래 예측 가운데 L1·L2·LB2 는 BM25F 평가에서, H4 는 가지치기 정확성 행렬에서 잰다.

- **δ = 1 (L1).** `lb2_bm25fplus_same_field` 와 `delta_one_suffices` 에 따르면, k1 ≤ 4.83 이면(기본값 0.9 포함) δ = 1 은 조정으로 고른 필드 가중치·b_f 가 무엇이든 같은 필드 안의 LB2 를 지킨다. 예측(H1′): 긴 문서 층에서 BM25F+ − BM25F ≥ 0, 층 밖에서는 차이가 없다.
- **필드 바닥 (L2).** 질의어가 제목·헤딩 같은 짧은 필드에 있으면 본문이 아무리 길어도 기여가 그 필드만으로 정해지는 하한 아래로 내려가지 않는다. 예측(H5): 긴 문서 층에서 BM25F − BM25 의 이득은 정답 문서의 짧은 필드에 질의어가 있는 질의에 몰리고, BM25F+ − BM25F 의 이득은 그렇지 않은 질의에 몰린다.
- **문턱 (LB2).** BM25 (0.9, 0.4) 가 LB2 를 어기는 길이는 D1 이 평균 길이면 12.73×avdl, D1 길이를 최악으로 잡으면 11.9×avdl 위다. 그보다 짧은 문서에서는 BM25+ 의 이득이 작을 것으로 본다.
- **가지치기 = 전수 (H4).** 가지치기에서도 자르지 않은 문서의 최종 점수는 전수와 같은 함수·같은 입력·같은 순서로 낸다(그래서 점수 비트가 같은 것은 증명이 아니라 구성이다). 자른 문서가 상위 k 밖이라는 것은 `score_le_upper_f64`(f64 에서 `s ≤ ub`)와 `prune_daat`·`prune_strict` 가 준다. 예측: MIRACL 행렬(arm 4 × k 3 × 채점 5 × 전략 2)에서 (docid, 순위, 점수 비트) 불일치 0, 상한 감시 위반 0.

## 실수와 f64

`Bm25.lean`·`Ranking.lean` 의 정리는 실수 위의 명제다. 엔진의 점수는 f64 이고 연산 순서를 `Bm25`·`Bm25Plus` 의 함수에 고정했다(`crates/hapax-core/src/search.rs`). 둘이 갈리는 곳은 경계다.

- `sat_lt_bound` 는 k1 > 0 이면 몫 `< k1 + 1` 이라고 말한다. f64 에서는 norm 이 tf 에 비해 아주 작으면(norm = k1·B 가 tf·2⁻⁵³ 쯤 아래, 예: k1 1e-20) `tf + norm` 이 tf 로 반올림되어, 몫이 `k1 + 1` 과 같거나 끝자리 하나만큼 넘을 수 있다.
- 그래서 엄격한 부등식을 보는 코드 시험(`crates/hapax-core/tests/scorer.rs`, I-8)은 반올림이 닿지 않는 k1 ≥ 0.1 범위에서 돈다. `Bm25::new` 는 0 < k1 < 0.1 도 받는다.
- BM25+ 의 아래쪽(`몫 > c_t·idf·δ`)도 실수에서는 엄격하지만, f64 에서는 q 가 δ 에 비해 아주 작으면 `q + δ` 가 δ 로 반올림되어 등호가 된다.
- LB2 문턱·L1·L2 는 실수 위의 크기 비교다. f64 점수가 문턱 바로 근처에서 같은 방향으로 갈리는지는 증명하지 않았다.
- 엔진과 oracle 의 일치는 증명이 아니라 시험(I-6, (docid, 점수 비트))으로 본다.

`Float.lean` 은 f64 를 반올림 모형으로 다룬다. 모형이 가정하는 것(A1–A4)과 코드에서 그것을 주는 곳:

| 가정 | 뜻 | 코드 |
|---|---|---|
| (A1) 상대 오차 | 음 아닌 결과 x 에서 `\|r(x) − x\| ≤ u·x`, u = 2⁻⁵³(가장 가까운 값 반올림). f64 에서는 정상 범위에서만 맞다 | (A4) 가 범위를 준다 |
| (A2) 단조 | x ≤ y 이면 `r(x) ≤ r(y)` | IEEE 754 반올림의 성질 |
| (A3) 쓴 순서, FMA 없음 | 연산마다 `r` 을 한 번 씌운다. 모형의 식은 코드의 식을 그대로 옮긴 것이다: `flNorm` = `k1 * ((1.0 - b) + b * (dl / avgdl))`(`Bm25::norm`), `flTerm` = `weight * ((tf * (k1 + 1.0)) / (tf + norm))`(`Bm25::term_score`), `flTermPlus` = `weight * (q + delta)`(`Bm25Plus::term_score`), `flSum` = 누적기 `*slot += score`(0.0 부터 질의 순서), `r(B·m)` = `bounds::upper` 의 `sum * (1.0 + MARGIN)` | Rust 는 `mul_add` 를 부르지 않으면 곱셈·덧셈을 합치지 않는다. 시험 `term_score_bits_follow_written_order`(`search/bounds.rs`)가 엔진의 norm·몫을 연산마다 끊어 계산한 비트와 견주고, `mul_add` 로 합친 norm 은 같은 입력에서 비트가 달라짐을 보인다. `Bm25::norm` 과 모듈 문서에 `mul_add`(clippy `suboptimal_flops` 의 제안)를 쓰지 말라고 적었다 |
| (A4) 서브노멀·넘침 없음 | 위 사슬(단어 몫·합·`upper`)의 중간값이 정상 범위의 유한한 양수다 | `Bm25::MAX_K1`·`Bm25Plus::MAX_DELTA`, N < 2³¹, tf ≥ 1 이라 몫은 1.08e−19 이상 1.81e17 이하다. 아래 끝은 가장 작은 idf(df = N = 2³¹ − 1 에서 ln(1 + 0.5/(N + 0.5)) ≈ 2.33e−10)와 가장 작은 q(tf 1, k1 = MAX_K1, b 1, dl/avgdl = N 에서 (k1 + 1)/(1 + k1·N) ≈ 4.66e−10)의 곱 ≈ 0.5/N² 이다. 위 끝은 가장 큰 가중치(질의에 u32::MAX 번, df 1: ≈ 9.05e10)와 k1 + 1 + δ ≈ 2e6 의 곱이다. 1,025 단어 합에 여유를 건 `upper` 도 1.86e20 남짓으로 유한하다. 시험 `a4_chain_is_normal_at_extremes`(`search/bounds.rs`)가 이 끝값들을 포함한 격자 28,800 경우에서 사슬 중간값이 모두 정상 범위의 양수이고 몫이 이 범위에 드는지 본다. 서브노멀이 생길 수 있는 곳은 norm 계산 안뿐이다: b 가 서브노멀이면 `b * (dl / avgdl)`, k1 이 서브노멀이면 norm 자체. norm 에는 (A2) 만 쓴다(`flNorm_mono` 는 아무 단조 `r` 에 대해 선다). norm 값은 몫 사슬에 주어진 실수 n·M 으로 들어가고, tf + n ≥ 1 이라 그 뒤는 다시 정상 범위다 |

- 상수와 w·a·n 은 엔진과 상한이 같은 f64 값을 함께 쓴다: w = `Bm25::weight`(질의당 한 번), a = `k1 + 1.0`, n = 엔진이 미리 계산한 norm, M = 같은 `Bm25::norm` 에 min dl 을 넣은 값, m = `1 + 2⁻⁴⁰`(f64 로 정확). 그래서 모형은 이 값들을 주어진 실수로 둔다. `ln` 의 플랫폼 차이는 w 를 함께 쓰므로 정리에 들어오지 않는다.
- 모형과 코드를 잇는 것: 정상 범위에서는 f64 반올림이고 그 밖에서는 항등인 함수는 단조이고 `Rnd 2⁻⁵³` 다. (A4) 아래에서 사슬의 값은 모두 정상 범위라 그 값들에서 f64 반올림과 같다. 그래서 이 함수를 `R` 로 넣은 `flTerm_le_corner`·`score_le_upper_f64` 는 코드가 낸 f64 값에 대한 명제다. norm 쪽 `flNorm_mono` 는 실제 f64 반올림(단조)을 `r` 로 넣는다.
- `bounds::Bounds` 는 `Searcher::bounds()` 로만 얻는다. 채점·avgdl·문서마다 norm 이 최종 점수를 내는 검색기의 것이라, 꼭짓점의 M(min dl 의 norm)과 최종 점수의 n 이 같은 함수·같은 avgdl·같은 길이에서 나온다(`M ≤ n` 이 `flNorm_mono` 로 선다). `with_lengths`(길이를 바꾼 norm)·BM25F 검색기와 범위 밖 매개변수·avgdl 이면 `None` 이고 전수로 답한다.
- 정리가 말하는 것은 "모형을 지키는 f64 계산에서 최종 점수 ≤ 비교값" 이다. 코드가 모형을 지키는지는 증명하지 않는다. 그것은 위 시험과 상한 감시(I-11: 끝까지 채점한 문서마다 최종 점수 ≤ 마지막으로 견준 `upper`)가 실행에서 본다. 위반이 나오면 정리가 아니라 A1–A4 가운데 하나가 코드와 어긋난 것이다.
- `Rnd` 의 (A1) 은 모든 음 아닌 실수에 대해 적었다. 실제 f64 반올림은 서브노멀 범위에서 이 꼴을 어긴다(서브노멀의 오차는 상대가 아니라 절대 2⁻¹⁰⁷⁵ 이하이고, 0 으로 내리면 오차가 x 자체다). 그래서 실제 f64 반올림을 그대로 `R` 로 넣지 않고 위의 "정상 범위 밖은 항등" 함수를 넣는다. 둘이 사슬의 값에서 같다는 것이 (A4) 다.

## 출처

- Y. Lv, C. Zhai. Lower-bounding term frequency normalization. CIKM 2011. 식 (5), (17), (18).
- H. Fang, T. Tao, C. Zhai. A formal study of information retrieval heuristics. SIGIR 2004(제약 이름 TFC1).
- S. Robertson, H. Zaragoza, M. Taylor. Simple BM25 extension to multiple weighted fields. CIKM 2004(BM25F).
