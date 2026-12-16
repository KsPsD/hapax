import Mathlib

/-!
# BM25 · BM25+ · BM25F 의 성질

엔진(`crates/hapax-core/src/search.rs`)이 쓰는 채점 식의 성질을 실수 위에서 증명한다.
코드의 점수는 f64 라서, 경계에서는 끝자리 반올림만큼 다를 수 있다(`proofs/README.md`).

기호
- `K k1 b avdl L = k1·(1 − b + b·L/avdl)`: 코드의 `norm`.
- `q k1 b avdl tf L = tf·(k1+1)/(tf + K)`: 코드의 단어 몫에서 가중치를 뺀 괄호 안.
- `Bn b avg len = 1 − b + b·len/avg`: BM25F 의 필드 정규화 `B_f(d)`.
- `sat k1 x = x·(k1+1)/(x + k1)`: 포화. BM25F 는 pseudo-tf 에 이것을 한 번 씌운다. `q = sat(tf/Bn)` 이다
  (`q_eq_sat`).

묶음
1. 기본 성질: IDF 가 음수가 아니다, tf 에 단조, 포화 상한(I-8), 부분가법성.
2. LB2(Lv·Zhai 2011): BM25 의 길이 문턱과 BM25+ 의 δ 조건. 견주는 문서 D1 이 평균 길이이고 q1 이 한 번일 때.
3. L1 `sat_incr_le`: 포화 증분의 고른 상한. 그 따름으로 D1 의 길이·필드 가중치와 상관없는 δ 조건과,
   D1 길이를 최악으로 잡은 BM25 문턱.
4. BM25F 정의와 L2 `bm25f_field_floor`.
-/

noncomputable section

namespace Hapax

open Finset

/-! ## 1. 정의와 기본 성질 -/

/-- 길이 정규화 `K = k1·(1 − b + b·L/avdl)`. 코드의 `Bm25::norm`. -/
def K (k1 b avdl L : ℝ) : ℝ := k1 * (1 - b + b * L / avdl)

/-- BM25 단어 몫의 괄호 안 `tf·(k1+1)/(tf + K)`. 코드의 `q(t, d)`. -/
def q (k1 b avdl tf L : ℝ) : ℝ := tf * (k1 + 1) / (tf + K k1 b avdl L)

/-- 엔진의 IDF `ln(1 + (N − df + 0.5)/(df + 0.5))`. -/
def idf (N df : ℝ) : ℝ := Real.log (1 + (N - df + 0.5) / (df + 0.5))

/-- 필드 정규화 `B_f(d) = (1 − b_f) + b_f·len_f(d)/avglen_f`. 필드가 하나면 `K = k1·Bn` 이다. -/
def Bn (b avg len : ℝ) : ℝ := 1 - b + b * len / avg

/-- 포화 `sat(x) = x·(k1+1)/(x + k1)`. -/
def sat (k1 x : ℝ) : ℝ := x * (k1 + 1) / (x + k1)

/-- 0 ≤ df ≤ N 이면 IDF 는 음수가 아니다. 원래 Robertson–Spärck Jones IDF `ln((N − df + 0.5)/(df + 0.5))` 는
df > N/2 에서 음수가 된다. 엔진은 앞에 `1 +` 를 붙인 꼴을 쓴다. -/
theorem idf_nonneg {N df : ℝ} (h0 : 0 ≤ df) (h1 : df ≤ N) : 0 ≤ idf N df := by
  unfold idf
  apply Real.log_nonneg
  have : 0 ≤ (N - df + 0.5) / (df + 0.5) := by
    apply div_nonneg <;> linarith
  linarith

/-- 0 ≤ df ≤ N 이면 IDF 는 양수다. 그래서 단어가 있는 문서의 몫은 0 보다 크다(I-8 의 아래쪽). -/
theorem idf_pos {N df : ℝ} (h0 : 0 ≤ df) (h1 : df ≤ N) : 0 < idf N df := by
  unfold idf
  apply Real.log_pos
  have : 0 < (N - df + 0.5) / (df + 0.5) := by
    apply div_pos <;> linarith
  linarith

theorem Bn_pos {b avg len : ℝ} (hb0 : 0 ≤ b) (hb1 : b ≤ 1) (ha : 0 < avg) (hL : 0 < len) :
    0 < Bn b avg len := by
  unfold Bn
  rcases lt_or_eq_of_le hb1 with h | h
  · have : 0 ≤ b * len / avg := div_nonneg (mul_nonneg hb0 hL.le) ha.le
    linarith
  · rw [h]
    have e : (1:ℝ) - 1 + 1 * len / avg = len / avg := by ring
    rw [e]; exact div_pos hL ha

theorem K_eq (k1 b avdl L : ℝ) : K k1 b avdl L = k1 * Bn b avdl L := rfl

theorem K_pos {k1 b avdl L : ℝ} (hk : 0 < k1) (hb0 : 0 ≤ b) (hb1 : b ≤ 1) (ha : 0 < avdl)
    (hL : 0 < L) : 0 < K k1 b avdl L := by
  rw [K_eq]; exact mul_pos hk (Bn_pos hb0 hb1 ha hL)

/-- TFC1: tf 가 늘면 몫이 오른다. `Kv` 자리에 `K` 를 넣으면 BM25, `k1` 을 넣으면 `sat`. -/
theorem sat_strictMono {k1 Kv x y : ℝ} (hk : 0 < k1) (hK : 0 < Kv) (hx : 0 ≤ x) (hxy : x < y) :
    x * (k1 + 1) / (x + Kv) < y * (k1 + 1) / (y + Kv) := by
  rw [div_lt_div_iff₀ (by linarith) (by linarith)]
  nlinarith [mul_pos (mul_pos (sub_pos.mpr hxy) (by linarith : (0:ℝ) < k1 + 1)) hK]

/-- 포화 상한: 어떤 tf 에서도 몫은 `k1 + 1` 보다 작다. 설계 불변조건 I-8 의 위쪽이다(실수 위). -/
theorem sat_lt_bound {k1 Kv x : ℝ} (hk : 0 < k1) (hK : 0 < Kv) (hx : 0 ≤ x) :
    x * (k1 + 1) / (x + Kv) < k1 + 1 := by
  rw [div_lt_iff₀ (by linarith)]
  nlinarith [mul_pos (by linarith : (0:ℝ) < k1 + 1) hK]

/-- 부분가법성 `f(a + c) ≤ f(a) + f(c)`. 필드마다 따로 포화시켜 더하면, pseudo-tf 를 합친 뒤 한 번
포화시키는 BM25F 보다 점수가 크거나 같다. BM25F 가 포화를 한 번만 하는 까닭이다. -/
theorem sat_subadd {k1 Kv a c : ℝ} (hk : 0 < k1) (hK : 0 < Kv) (ha : 0 ≤ a) (hc : 0 ≤ c) :
    (a + c) * (k1 + 1) / (a + c + Kv) ≤ a * (k1 + 1) / (a + Kv) + c * (k1 + 1) / (c + Kv) := by
  have h1 : a * (k1 + 1) / (a + c + Kv) ≤ a * (k1 + 1) / (a + Kv) :=
    div_le_div_of_nonneg_left (mul_nonneg ha (by linarith)) (by linarith) (by linarith)
  have h2 : c * (k1 + 1) / (a + c + Kv) ≤ c * (k1 + 1) / (c + Kv) :=
    div_le_div_of_nonneg_left (mul_nonneg hc (by linarith)) (by linarith) (by linarith)
  rw [add_mul, add_div]
  linarith

theorem sat_pos {k1 x : ℝ} (hk : 0 < k1) (hx : 0 < x) : 0 < sat k1 x := by
  unfold sat; have : 0 < k1 + 1 := by linarith
  positivity

theorem sat_mono {k1 x y : ℝ} (hk : 0 < k1) (hx : 0 ≤ x) (hxy : x ≤ y) : sat k1 x ≤ sat k1 y := by
  rcases lt_or_eq_of_le hxy with h | h
  · exact (sat_strictMono hk hk hx h).le
  · rw [h]

/-- 필드 하나·가중치 1 이면 BM25F 의 포화는 BM25 의 몫과 같다: `q = sat(tf/Bn)`. -/
theorem q_eq_sat {k1 b avdl tf L : ℝ} (hk : 0 < k1) (htf : 0 ≤ tf) (hB : 0 < Bn b avdl L) :
    q k1 b avdl tf L = sat k1 (tf / Bn b avdl L) := by
  unfold q sat
  rw [K_eq]
  generalize Bn b avdl L = B at hB ⊢
  have hB' : B ≠ 0 := hB.ne'
  have h1 : tf + k1 * B ≠ 0 := by positivity
  rw [div_add' _ _ _ hB', div_mul_eq_mul_div, div_div_div_cancel_right₀ hB']

/-! ## 2. LB2 (Lv·Zhai 2011) — D1 이 평균 길이이고 q1 이 한 번일 때

두 단어 질의 {q1, q2}, 두 단어의 IDF 가 같다(1 로 두고 약분한다). 문서는 (q1 횟수, q2 횟수, 길이)로 적는다.
- 가정: D1 = (c1, 0, |D1|), D2 = (x, 0, |D2|), c1 > 0, x > 0, 두 점수가 같다.
- D1′ 은 D1 에 q1 을 하나 더하고 질의어가 아닌 단어 하나를 뺀 것, D2′ 은 D2 에 q2 를 처음 넣고 질의어가 아닌
  단어 하나를 뺀 것이다. 그래서 길이는 그대로다.
- LB2: 새 단어를 덮는 쪽(D2′)이 같은 단어를 되풀이한 쪽(D1′)보다 높아야 한다.

이 절의 정리는 |D1| = avdl, c1 = 1 인 경우다(논문 식 (5)·(17)–(18) 의 유도와 같은 범위).
|D1| 과 c1 ≥ 1 을 풀어 둔 것은 3절이다. -/

/-- 두 단어 질의의 BM25 점수 -/
def S2 (k1 b avdl c1 c2 L : ℝ) : ℝ := q k1 b avdl c1 L + q k1 b avdl c2 L

lemma K_avdl {k1 b avdl : ℝ} (ha : 0 < avdl) : K k1 b avdl avdl = k1 := by
  unfold K
  rw [mul_div_assoc, div_self ha.ne']
  ring

lemma q_zero (k1 b avdl L : ℝ) : q k1 b avdl 0 L = 0 := by
  simp [q]

lemma q_one_avdl {k1 b avdl : ℝ} (hk : 0 < k1) (ha : 0 < avdl) : q k1 b avdl 1 avdl = 1 := by
  unfold q
  rw [K_avdl ha, one_mul, add_comm 1 k1]
  exact div_self (by linarith : (0:ℝ) < k1 + 1).ne'

lemma key_iff {k1 Kv : ℝ} (hk : 0 < k1) (hK : 0 < Kv) :
    2 * (k1 + 1) / (2 + k1) < 1 + 1 * (k1 + 1) / (1 + Kv) ↔ k1 * Kv < k1 ^ 2 + 2 * k1 + 2 := by
  have h2 : (0:ℝ) < 2 + k1 := by linarith
  have h1 : (0:ℝ) < 1 + Kv := by linarith
  rw [one_mul, one_add_div h1.ne', div_lt_div_iff₀ h2 h1]
  constructor <;> intro h <;> nlinarith

lemma bound_iff {k1 b avdl L2 : ℝ} (hk : 0 < k1) (hb : 0 < b) (ha : 0 < avdl) :
    k1 * (k1 * (1 - b + b * L2 / avdl)) < k1 ^ 2 + 2 * k1 + 2 ↔
      L2 < ((2 * k1 + 2) / (k1 ^ 2 * b) + 1) * avdl := by
  have hkb : 0 < k1 ^ 2 * b := by positivity
  rw [div_add_one hkb.ne', div_mul_eq_mul_div, lt_div_iff₀ hkb]
  have e : k1 * (k1 * (1 - b + b * L2 / avdl)) = k1 ^ 2 * (1 - b) + k1 ^ 2 * b * L2 / avdl := by
    ring
  rw [e]
  constructor
  · intro h
    have h' : k1 ^ 2 * b * L2 / avdl < k1 ^ 2 * b + 2 * k1 + 2 := by linarith
    rw [div_lt_iff₀ ha] at h'
    linarith
  · intro h
    have h' : k1 ^ 2 * b * L2 / avdl < k1 ^ 2 * b + 2 * k1 + 2 := by
      rw [div_lt_iff₀ ha]; linarith
    linarith

/-- Lv·Zhai(2011) 식 (5): |D1| = avdl 이면 BM25 는 `|D2| < ((2k1+2)/(k1²b) + 1)·avdl` 일 때만 LB2 를 지킨다. -/
theorem lb2_bm25_iff {k1 b avdl L2 x : ℝ} (hk : 0 < k1) (hb0 : 0 < b) (hb1 : b ≤ 1)
    (ha : 0 < avdl) (hL : 0 < L2)
    (heq : S2 k1 b avdl 1 0 avdl = S2 k1 b avdl x 0 L2) :
    S2 k1 b avdl 2 0 avdl < S2 k1 b avdl x 1 L2 ↔
      L2 < ((2 * k1 + 2) / (k1 ^ 2 * b) + 1) * avdl := by
  have hK : 0 < K k1 b avdl L2 := K_pos hk hb0.le hb1 ha hL
  have hx1 : q k1 b avdl x L2 = 1 := by
    have h := heq
    simp only [S2, q_zero, add_zero, q_one_avdl hk ha] at h
    exact h.symm
  simp only [S2, q_zero, add_zero, hx1]
  have e2 : q k1 b avdl 2 avdl = 2 * (k1 + 1) / (2 + k1) := by
    unfold q; rw [K_avdl ha]
  rw [e2]
  unfold q
  rw [key_iff hk hK]
  unfold K
  exact bound_iff hk hb0 ha

/-- (k1, b) = (1.2, 0.75) 의 문턱: 137/27 ≈ 5.07 × avdl. -/
theorem lb2_threshold_1_2_0_75 :
    ((2 * (6/5:ℝ) + 2) / ((6/5) ^ 2 * (3/4)) + 1) = 137 / 27 := by norm_num

/-- (k1, b) = (0.9, 0.4)(엔진 기본값)의 문턱: 1031/81 ≈ 12.73 × avdl. -/
theorem lb2_threshold_0_9_0_4 :
    ((2 * (9/10:ℝ) + 2) / ((9/10) ^ 2 * (2/5)) + 1) = 1031 / 81 := by norm_num

/-- BM25+: 단어가 있는 문서에서만 몫에 δ 를 더한다. 코드의 `Bm25Plus::term_score` 의 괄호 안. -/
def qPlus (δ k1 b avdl tf L : ℝ) : ℝ := if tf = 0 then 0 else q k1 b avdl tf L + δ

def S2p (δ k1 b avdl c1 c2 L : ℝ) : ℝ := qPlus δ k1 b avdl c1 L + qPlus δ k1 b avdl c2 L

/-- Lv·Zhai(2011) 식 (17)–(18): |D1| = avdl 이면 BM25+ 는 δ ≥ k1/(k1+2) 일 때 모든 |D2| 에서 LB2 를 지킨다. -/
theorem lb2_bm25plus {δ k1 b avdl L2 x : ℝ} (hk : 0 < k1) (hb0 : 0 ≤ b) (hb1 : b ≤ 1)
    (ha : 0 < avdl) (hL : 0 < L2) (hx : 0 < x) (hδ : k1 / (k1 + 2) ≤ δ)
    (heq : S2p δ k1 b avdl 1 0 avdl = S2p δ k1 b avdl x 0 L2) :
    S2p δ k1 b avdl 2 0 avdl < S2p δ k1 b avdl x 1 L2 := by
  have hK : 0 < K k1 b avdl L2 := K_pos hk hb0 hb1 ha hL
  have hx1 : q k1 b avdl x L2 = 1 := by
    have h := heq
    simp only [S2p, qPlus, if_neg one_ne_zero, if_neg hx.ne', ↓reduceIte, add_zero,
      q_one_avdl hk ha] at h
    linarith
  simp only [S2p, qPlus, if_neg (two_ne_zero : (2:ℝ) ≠ 0), if_neg hx.ne',
    if_neg one_ne_zero, ↓reduceIte, add_zero, hx1]
  have e2 : q k1 b avdl 2 avdl = 1 + k1 / (k1 + 2) := by
    unfold q; rw [K_avdl ha]
    have h2 : (k1 + 2) ≠ 0 := (by linarith : (0:ℝ) < k1 + 2).ne'
    have h2' : (2 + k1) ≠ 0 := (by linarith : (0:ℝ) < 2 + k1).ne'
    field_simp
    ring
  have hpos : 0 < q k1 b avdl 1 L2 := by
    unfold q; positivity
  rw [e2]
  linarith

/-- LB2 의 전제가 비어 있지 않다: 어떤 D1 = (c1, 0, |D1|) 에 대해서도 점수가 같은 D2 의 q1 횟수
x = c1·Bn(|D2|)/Bn(|D1|) 가 있다(|D1| = avdl, c1 = 1 이면 x = K(|D2|)/k1). BM25+ 에서도 같은 x 가 동점을 낸다.
x 는 실수다. tf 가 정수여야 하면 대부분의 길이에서 이런 D2 가 없다. -/
theorem lb2_premise_nonvacuous {k1 b avdl L1 L2 c1 : ℝ} (hk : 0 < k1) (hb0 : 0 ≤ b) (hb1 : b ≤ 1)
    (ha : 0 < avdl) (hL1 : 0 < L1) (hL2 : 0 < L2) (hc : 0 < c1) :
    ∃ x > 0, S2 k1 b avdl c1 0 L1 = S2 k1 b avdl x 0 L2 ∧
      ∀ δ, S2p δ k1 b avdl c1 0 L1 = S2p δ k1 b avdl x 0 L2 := by
  have hB1 : 0 < Bn b avdl L1 := Bn_pos hb0 hb1 ha hL1
  have hB2 : 0 < Bn b avdl L2 := Bn_pos hb0 hb1 ha hL2
  have hx : 0 < c1 * Bn b avdl L2 / Bn b avdl L1 := by positivity
  have hq : q k1 b avdl c1 L1 = q k1 b avdl (c1 * Bn b avdl L2 / Bn b avdl L1) L2 := by
    rw [q_eq_sat hk hc.le hB1, q_eq_sat hk hx.le hB2]
    congr 1
    field_simp
  refine ⟨_, hx, ?_, fun δ => ?_⟩
  · simp only [S2, q_zero, add_zero, hq]
  · simp only [S2p, qPlus, if_neg hc.ne', if_neg hx.ne', ↓reduceIte, add_zero, hq]

/-! ## 3. L1 — 포화 증분의 고른 상한

`sat(x + a) − sat(x)` 는 이미 x 만큼 있는 단어에 a 를 더했을 때 몫이 늘어나는 양이다. `x ≥ a` 이면 이 양은
`(k1+1)·(3 − 2√2)` 를 넘지 않는다. BM25F 에서 a 는 한 필드에 단어 하나를 더할 때 pseudo-tf 가 느는 양
`w_f/B_f(d)` 이고, `x ≥ a` 는 그 필드에 이미 같은 단어가 있다는 뜻이다. -/

/-- 증분의 닫힌 꼴 `sat(x + a) − sat(x) = (k1+1)·k1·a / ((x + a + k1)(x + k1))`. -/
theorem sat_add_sub {k1 a x : ℝ} (hk : 0 < k1) (ha : 0 ≤ a) (hx : 0 ≤ x) :
    sat k1 (x + a) - sat k1 x = (k1 + 1) * k1 * a / ((x + a + k1) * (x + k1)) := by
  unfold sat
  have h1 : x + a + k1 ≠ 0 := by positivity
  have h2 : x + k1 ≠ 0 := by positivity
  rw [div_sub_div _ _ h1 h2]
  congr 1
  ring

lemma sqrt_two_sq : Real.sqrt 2 ^ 2 = 2 := Real.sq_sqrt (by norm_num)

lemma sqrt_two_pos : 0 < Real.sqrt 2 := Real.sqrt_pos.mpr (by norm_num)

lemma sqrt_two_lt : Real.sqrt 2 < 3 / 2 := by
  nlinarith [sqrt_two_sq, sqrt_two_pos]

/-- `(3 − 2√2)(3 + 2√2) = 1` -/
lemma three_sub_mul_three_add : (3 - 2 * Real.sqrt 2) * (3 + 2 * Real.sqrt 2) = 1 := by
  linear_combination (-4) * sqrt_two_sq

/-- **L1** `k1 > 0`, `a > 0`, `x ≥ a` 이면 `sat(x + a) − sat(x) ≤ (k1+1)·(3 − 2√2)`.

증명의 뼈대: 증분은 x 에 대해 줄어드므로 x = a 에서 가장 크다. 거기서
`(3 − 2√2)(2a + k1)(a + k1) − k1·a = (3 − 2√2)(√2·a − k1)² ≥ 0` 이다. -/
theorem sat_incr_le {k1 a x : ℝ} (hk : 0 < k1) (ha : 0 < a) (hxa : a ≤ x) :
    sat k1 (x + a) - sat k1 x ≤ (k1 + 1) * (3 - 2 * Real.sqrt 2) := by
  have hr2 := sqrt_two_sq
  have hrl := sqrt_two_lt
  set r := Real.sqrt 2 with hr
  have hx : 0 < x := lt_of_lt_of_le ha hxa
  have hD : 0 < (x + a + k1) * (x + k1) := by positivity
  rw [sat_add_sub hk ha.le hx.le, div_le_iff₀ hD]
  have hs : 0 ≤ 3 - 2 * r := by linarith
  have key : k1 * a ≤ (3 - 2 * r) * ((2 * a + k1) * (a + k1)) := by
    have e : (3 - 2 * r) * ((2 * a + k1) * (a + k1)) - k1 * a = (3 - 2 * r) * (r * a - k1) ^ 2 := by
      linear_combination (-(3 - 2 * r) * a ^ 2 - 4 * a * k1) * hr2
    nlinarith [mul_nonneg hs (sq_nonneg (r * a - k1))]
  have mono : (2 * a + k1) * (a + k1) ≤ (x + a + k1) * (x + k1) := by nlinarith
  have h3 : k1 * a ≤ (3 - 2 * r) * ((x + a + k1) * (x + k1)) :=
    le_trans key (mul_le_mul_of_nonneg_left mono hs)
  have h4 := mul_le_mul_of_nonneg_left h3 (by linarith : (0:ℝ) ≤ k1 + 1)
  calc (k1 + 1) * k1 * a = (k1 + 1) * (k1 * a) := by ring
    _ ≤ (k1 + 1) * ((3 - 2 * r) * ((x + a + k1) * (x + k1))) := h4
    _ = (k1 + 1) * (3 - 2 * r) * ((x + a + k1) * (x + k1)) := by ring

/-- L1 의 등호: `x = a = k1/√2` 에서 증분이 정확히 `(k1+1)·(3 − 2√2)` 다. 그래서 상한을 더 줄일 수 없다. -/
theorem sat_incr_eq {k1 : ℝ} (hk : 0 < k1) :
    sat k1 (k1 / Real.sqrt 2 + k1 / Real.sqrt 2) - sat k1 (k1 / Real.sqrt 2) =
      (k1 + 1) * (3 - 2 * Real.sqrt 2) := by
  have hr2 := sqrt_two_sq
  have hr0 := sqrt_two_pos
  set r := Real.sqrt 2 with hr
  have ha : 0 < k1 / r := div_pos hk hr0
  have hra : r * (k1 / r) = k1 := mul_div_cancel₀ k1 hr0.ne'
  rw [sat_add_sub hk ha.le ha.le]
  generalize k1 / r = a at ha hra ⊢
  have hD : (a + a + k1) * (a + k1) ≠ 0 := by positivity
  rw [div_eq_iff hD]
  linear_combination (-(k1 + 1) * (3 - 2 * r) * (r * a - k1)) * hra +
    ((k1 + 1) * ((3 - 2 * r) * a ^ 2 + 4 * a * k1)) * hr2

/-- L1 은 2절의 δ 조건을 덮는다: D1 이 평균 길이(a = x = 1)일 때 증분이 `k1/(k1+2)` 이므로
`k1/(k1+2) ≤ (k1+1)(3 − 2√2)` 이다. -/
theorem bm25plus_bound_le_uniform {k1 : ℝ} (hk : 0 < k1) :
    k1 / (k1 + 2) ≤ (k1 + 1) * (3 - 2 * Real.sqrt 2) := by
  have h := sat_incr_le hk one_pos le_rfl
  rw [sat_add_sub hk zero_le_one zero_le_one] at h
  have e : (k1 + 1) * k1 * 1 / ((1 + 1 + k1) * (1 + k1)) = k1 / (k1 + 2) := by
    have h1 : (1 + 1 + k1) * (1 + k1) ≠ 0 := by positivity
    have h2 : k1 + 2 ≠ 0 := by positivity
    rw [div_eq_div_iff h1 h2]
    ring
  rwa [e] at h

/-- δ = 1 은 `k1 ≤ 2 + 2√2 ≈ 4.83` 이면 L1 의 조건을 채운다. -/
theorem delta_one_suffices {k1 : ℝ} (hk : k1 ≤ 2 + 2 * Real.sqrt 2) :
    (k1 + 1) * (3 - 2 * Real.sqrt 2) ≤ 1 := by
  have hs : 0 ≤ 3 - 2 * Real.sqrt 2 := by linarith [sqrt_two_lt]
  have := mul_le_mul_of_nonneg_right (by linarith : k1 + 1 ≤ 3 + 2 * Real.sqrt 2) hs
  linarith [three_sub_mul_three_add]

/-- L1 의 δ 조건(충분조건) `(k1+1)(3 − 2√2)` 의 값: k1 0.9 에서 0.326, 1.2 에서 0.378, 1.5 에서 0.429(소수 셋째 자리에서 반올림). -/
theorem uniform_delta_values :
    (0.3255:ℝ) < (0.9 + 1) * (3 - 2 * Real.sqrt 2) ∧ (0.9 + 1) * (3 - 2 * Real.sqrt 2) < 0.3265 ∧
    (0.3770:ℝ) < (1.2 + 1) * (3 - 2 * Real.sqrt 2) ∧ (1.2 + 1) * (3 - 2 * Real.sqrt 2) < 0.3780 ∧
    (0.4285:ℝ) < (1.5 + 1) * (3 - 2 * Real.sqrt 2) ∧ (1.5 + 1) * (3 - 2 * Real.sqrt 2) < 0.4295 := by
  have hr2 := sqrt_two_sq
  have hr0 := sqrt_two_pos
  have lo : (1.41421:ℝ) < Real.sqrt 2 := by nlinarith
  have hi : Real.sqrt 2 < 1.41422 := by nlinarith
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_⟩ <;> nlinarith

/-- L1 을 BM25 몫에 쓴 꼴: q1 이 c1 ≥ 1 번 있는 문서에 하나를 더하면 몫이 `(k1+1)(3 − 2√2)` 보다 많이 늘지 않는다.
`q(c, L) = sat(c/Bn)` 이고, `a = 1/Bn ≤ c1/Bn = x` 다. -/
lemma q_succ_sub_le {k1 b avdl L1 c1 : ℝ} (hk : 0 < k1) (hB1 : 0 < Bn b avdl L1) (hc : 1 ≤ c1) :
    q k1 b avdl (c1 + 1) L1 - q k1 b avdl c1 L1 ≤ (k1 + 1) * (3 - 2 * Real.sqrt 2) := by
  have ha1 : 0 < 1 / Bn b avdl L1 := div_pos one_pos hB1
  have hxa : 1 / Bn b avdl L1 ≤ c1 / Bn b avdl L1 := div_le_div_of_nonneg_right hc hB1.le
  have hincr := sat_incr_le hk ha1 hxa
  rw [← add_div, ← q_eq_sat hk (by linarith) hB1, ← q_eq_sat hk (by linarith) hB1] at hincr
  exact hincr

/-- **BM25+ 의 고른 δ 조건** `δ ≥ (k1+1)(3 − 2√2)` 이면 BM25+ 는 |D1|·|D2| 와 D1 의 q1 횟수 c1 ≥ 1 이
무엇이든 LB2 를 지킨다. 2절의 `lb2_bm25plus` 는 |D1| = avdl, c1 = 1 인 경우다. -/
theorem lb2_bm25plus_uniform {δ k1 b avdl L1 L2 c1 x : ℝ} (hk : 0 < k1) (hb0 : 0 ≤ b) (hb1 : b ≤ 1)
    (ha : 0 < avdl) (hL1 : 0 < L1) (hL2 : 0 < L2) (hc : 1 ≤ c1) (hx : 0 < x)
    (hδ : (k1 + 1) * (3 - 2 * Real.sqrt 2) ≤ δ)
    (heq : S2p δ k1 b avdl c1 0 L1 = S2p δ k1 b avdl x 0 L2) :
    S2p δ k1 b avdl (c1 + 1) 0 L1 < S2p δ k1 b avdl x 1 L2 := by
  have hc0 : c1 ≠ 0 := (by linarith : (0:ℝ) < c1).ne'
  have hc1 : c1 + 1 ≠ 0 := (by linarith : (0:ℝ) < c1 + 1).ne'
  have hx1 : q k1 b avdl x L2 = q k1 b avdl c1 L1 := by
    have h := heq
    simp only [S2p, qPlus, if_neg hc0, if_neg hx.ne', ↓reduceIte, add_zero] at h
    linarith
  simp only [S2p, qPlus, if_neg hc1, if_neg hx.ne', if_neg one_ne_zero, ↓reduceIte, add_zero, hx1]
  have hincr := q_succ_sub_le hk (Bn_pos hb0 hb1 ha hL1) hc
  have hK : 0 < K k1 b avdl L2 := K_pos hk hb0 hb1 ha hL2
  have hpos : 0 < q k1 b avdl 1 L2 := by
    unfold q; positivity
  linarith

/-! ### D1 길이를 최악으로 잡은 BM25 문턱

L1 을 BM25 에 쓰면, LB2 가 **모든** |D1| 에서 성립하는 |D2| 의 범위가 나온다. 문턱은
`T(k1, b) = ((2 + 2√2)/k1 − (1 − b))/b` 배의 avdl 이다. 등호를 내는 |D1| 은 `Bn = √2/k1` 인 길이라,
`k1·(1 − b) < √2` 여야 그런 길이가 있다(엔진 기본값 (0.9, 0.4) 와 (1.2, 0.75) 둘 다 해당). -/

/-- 최악 문턱의 배수 `((2 + 2√2)/k1 − (1 − b))/b` -/
def lb2WorstThreshold (k1 b : ℝ) : ℝ := ((2 + 2 * Real.sqrt 2) / k1 - (1 - b)) / b

lemma K_lt_worst_iff {k1 b avdl L : ℝ} (hk : 0 < k1) (hb : 0 < b) (ha : 0 < avdl) :
    K k1 b avdl L < 2 + 2 * Real.sqrt 2 ↔ L < lb2WorstThreshold k1 b * avdl := by
  have hT : lb2WorstThreshold k1 b * avdl =
      (2 + 2 * Real.sqrt 2 - k1 * (1 - b)) * avdl / (k1 * b) := by
    unfold lb2WorstThreshold
    field_simp
  rw [hT, lt_div_iff₀ (by positivity)]
  have e : K k1 b avdl L = k1 * (1 - b) + k1 * b * L / avdl := by unfold K; ring
  rw [e]
  constructor
  · intro h
    have h' : k1 * b * L / avdl < 2 + 2 * Real.sqrt 2 - k1 * (1 - b) := by linarith
    rw [div_lt_iff₀ ha] at h'
    linarith
  · intro h
    have h' : k1 * b * L / avdl < 2 + 2 * Real.sqrt 2 - k1 * (1 - b) := by
      rw [div_lt_iff₀ ha]; linarith
    linarith

lemma q_one_gt_iff {k1 Kv : ℝ} (hk : 0 < k1) (hK : 0 < Kv) :
    (k1 + 1) * (3 - 2 * Real.sqrt 2) < 1 * (k1 + 1) / (1 + Kv) ↔ Kv < 2 + 2 * Real.sqrt 2 := by
  have hst := three_sub_mul_three_add
  have hrl := sqrt_two_lt
  set r := Real.sqrt 2
  have hs : 0 < 3 - 2 * r := by linarith
  have hc : 0 < k1 + 1 := by linarith
  rw [one_mul, lt_div_iff₀ (by linarith)]
  constructor
  · intro h
    by_contra hge
    push Not at hge
    have h1 := mul_le_mul_of_nonneg_left (by linarith : 3 + 2 * r ≤ 1 + Kv) hs.le
    have h2 := mul_le_mul_of_nonneg_left (by linarith : (1:ℝ) ≤ (3 - 2 * r) * (1 + Kv)) hc.le
    nlinarith
  · intro h
    have h1 := mul_lt_mul_of_pos_left (by linarith : 1 + Kv < 3 + 2 * r) hs
    have h2 := mul_lt_mul_of_pos_left (by linarith : (3 - 2 * r) * (1 + Kv) < 1) hc
    nlinarith

/-- **최악 문턱** `k1·(1 − b) < √2` 이면: 모든 |D1|, D1 의 모든 q1 횟수 c1 ≥ 1, 점수가 같은 모든 D2 에서
BM25 가 LB2 를 지킨다 ↔ `|D2| < T(k1, b)·avdl`. 문턱을 내는 최악의 D1 은 c1 = 1 이다. -/
theorem lb2_bm25_worst_iff {k1 b avdl L2 : ℝ} (hk : 0 < k1) (hb0 : 0 < b) (hb1 : b ≤ 1)
    (ha : 0 < avdl) (hL2 : 0 < L2) (hfeas : k1 * (1 - b) < Real.sqrt 2) :
    (∀ L1 > 0, ∀ c1 ≥ 1, ∀ x > 0, S2 k1 b avdl c1 0 L1 = S2 k1 b avdl x 0 L2 →
        S2 k1 b avdl (c1 + 1) 0 L1 < S2 k1 b avdl x 1 L2) ↔
      L2 < lb2WorstThreshold k1 b * avdl := by
  have hr0 := sqrt_two_pos
  have hK2 : 0 < K k1 b avdl L2 := K_pos hk hb0.le hb1 ha hL2
  have hB2 : 0 < Bn b avdl L2 := Bn_pos hb0.le hb1 ha hL2
  rw [← K_lt_worst_iff hk hb0 ha, ← q_one_gt_iff hk hK2]
  have hq1 : q k1 b avdl 1 L2 = 1 * (k1 + 1) / (1 + K k1 b avdl L2) := rfl
  rw [← hq1]
  constructor
  · intro hall
    -- |D1| 을 Bn = √2/k1 이 되게 고른다. 그때 증분이 L1 의 등호값이다.
    set r := Real.sqrt 2
    have hrk : 1 - b < r / k1 := by rw [lt_div_iff₀ hk]; linarith
    set L1 := avdl * (r / k1 - (1 - b)) / b with hL1def
    have hL1 : 0 < L1 := by
      have : 0 < r / k1 - (1 - b) := by linarith
      positivity
    have hB1 : Bn b avdl L1 = r / k1 := by
      rw [hL1def]; unfold Bn; field_simp; ring
    have hB1pos : 0 < Bn b avdl L1 := by rw [hB1]; positivity
    set x := Bn b avdl L2 / Bn b avdl L1 with hxdef
    have hx : 0 < x := div_pos hB2 hB1pos
    have hxq : q k1 b avdl x L2 = q k1 b avdl 1 L1 := by
      rw [q_eq_sat hk hx.le hB2, q_eq_sat hk zero_le_one hB1pos, hxdef]
      congr 1
      field_simp
    have h := hall L1 hL1 1 le_rfl x hx (by simp only [S2, q_zero, add_zero, hxq])
    simp only [S2, q_zero, add_zero, hxq] at h
    have hinv : 1 / Bn b avdl L1 = k1 / r := by rw [hB1]; field_simp
    have eq := sat_incr_eq hk
    have e2 : ((1:ℝ) + 1) / Bn b avdl L1 = 1 / Bn b avdl L1 + 1 / Bn b avdl L1 := by ring
    rw [q_eq_sat hk (by norm_num) hB1pos, q_eq_sat hk zero_le_one hB1pos, e2, hinv] at h
    linarith
  · intro hgt L1 hL1 c1 hc x hx heq
    have hx1 : q k1 b avdl x L2 = q k1 b avdl c1 L1 := by
      simp only [S2, q_zero, add_zero] at heq
      exact heq.symm
    simp only [S2, q_zero, add_zero, hx1]
    have hincr := q_succ_sub_le hk (Bn_pos hb0.le hb1 ha hL1) hc
    linarith

/-- 최악 문턱의 값: (0.9, 0.4) 에서 11.91–11.92 × avdl, (1.2, 0.75) 에서 5.03–5.04 × avdl.
2절의 |D1| = avdl 문턱(12.73, 5.07)보다 조금 낮다. -/
theorem lb2_worst_values :
    (11.91:ℝ) < lb2WorstThreshold 0.9 0.4 ∧ lb2WorstThreshold 0.9 0.4 < 11.92 ∧
    (5.03:ℝ) < lb2WorstThreshold 1.2 0.75 ∧ lb2WorstThreshold 1.2 0.75 < 5.04 := by
  have hr2 := sqrt_two_sq
  have hr0 := sqrt_two_pos
  have lo : (1.41421:ℝ) < Real.sqrt 2 := by nlinarith
  have hi : Real.sqrt 2 < 1.41422 := by nlinarith
  have e1 : lb2WorstThreshold 0.9 0.4 = (50 + 50 * Real.sqrt 2) / 9 - 3 / 2 := by
    unfold lb2WorstThreshold; ring
  have e2 : lb2WorstThreshold 1.2 0.75 = (20 + 20 * Real.sqrt 2) / 9 - 1 / 3 := by
    unfold lb2WorstThreshold; ring
  rw [e1, e2]
  refine ⟨?_, ?_, ?_, ?_⟩ <;> linarith

/-- 두 기본값 모두 최악 문턱의 조건 `k1·(1 − b) < √2` 를 채운다. -/
theorem lb2_worst_feasible :
    (0.9:ℝ) * (1 - 0.4) < Real.sqrt 2 ∧ (1.2:ℝ) * (1 - 0.75) < Real.sqrt 2 := by
  have hr2 := sqrt_two_sq
  have hr0 := sqrt_two_pos
  have lo : (1:ℝ) < Real.sqrt 2 := by nlinarith
  constructor <;> linarith

/-! ## 4. BM25F

설계(4.1–4.2절)와 같은 꼴이다. 필드 집합 ι, 필드마다 가중치 `w_f > 0`, `b_f`, 평균 길이 `avglen_f`,
문서의 필드 길이 `len_f(d)`, 단어의 필드별 tf `tf_f`.
- pseudo-tf `x = Σ_{f : tf_f > 0} w_f·tf_f / B_f(d)`. tf 가 0 인 필드는 더하지 않는다.
- 단어 기여 BM25F `idf·sat(x)`, BM25F+ `idf·(sat(x) + δ)`(단어가 어느 필드에든 있을 때만).
- 문서 점수는 질의 단어마다 `c_t·기여` 를 더한 것이다. IDF 는 문서 단위 df 다. -/

section Fields

variable {ι : Type*} [Fintype ι]

/-- pseudo-tf `x = Σ_{f : tf_f > 0} w_f·tf_f / B_f(d)` -/
def pseudoTf (w bf avg len tf : ι → ℝ) : ℝ :=
  ∑ f ∈ univ.filter (fun f => 0 < tf f), w f * tf f / Bn (bf f) (avg f) (len f)

/-- BM25F 단어 기여 `idf·sat(x)` -/
def bm25fTerm (k1 idf : ℝ) (w bf avg len tf : ι → ℝ) : ℝ :=
  idf * sat k1 (pseudoTf w bf avg len tf)

/-- BM25F+ 단어 기여 `idf·(sat(x) + δ)`. 단어가 어느 필드에도 없으면 0. -/
def bm25fPlusTerm (δ k1 idf : ℝ) (w bf avg len tf : ι → ℝ) : ℝ :=
  if ∃ f, 0 < tf f then idf * (sat k1 (pseudoTf w bf avg len tf) + δ) else 0

/-- BM25F+ 문서 점수 `Σ_t c_t·bm25fPlusTerm(t, d)`. `tf t` 는 단어 t 의 필드별 tf 다. -/
def bm25fPlusScore {τ : Type*} (Q : Finset τ) (c idf : τ → ℝ) (δ k1 : ℝ) (w bf avg len : ι → ℝ)
    (tf : τ → ι → ℝ) : ℝ :=
  ∑ t ∈ Q, c t * bm25fPlusTerm δ k1 (idf t) w bf avg len (tf t)

/-- 필드 f 의 항 하나는 pseudo-tf 를 넘지 않는다. -/
lemma field_le_pseudoTf {w bf avg len tf : ι → ℝ} (hw : ∀ g, 0 < w g)
    (hB : ∀ g, 0 < tf g → 0 < Bn (bf g) (avg g) (len g)) (f : ι) (hf : 0 < tf f) :
    w f * tf f / Bn (bf f) (avg f) (len f) ≤ pseudoTf w bf avg len tf := by
  unfold pseudoTf
  apply single_le_sum (f := fun g => w g * tf g / Bn (bf g) (avg g) (len g))
  · intro g hg
    simp only [mem_filter, mem_univ, true_and] at hg
    have := hB g hg
    have := hw g
    positivity
  · simp [hf]

/-- **L2** 단어가 필드 f 에 있으면 BM25F 의 그 단어 기여는 `idf·sat(w_f·tf_f/B_f(d))` 이상이다.
하한은 필드 f 의 값(`w f`, `tf f`, `bf f`, `avg f`, `len f`)만 쓴다. 그래서 다른 필드가 아무리 길어도
(`len g`, g ≠ f 가 무엇이든) 이 아래로 내려가지 않는다. -/
theorem bm25f_field_floor {k1 idf : ℝ} (hk : 0 < k1) (hidf : 0 ≤ idf) {w bf avg len tf : ι → ℝ}
    (hw : ∀ g, 0 < w g) (hB : ∀ g, 0 < tf g → 0 < Bn (bf g) (avg g) (len g))
    (f : ι) (hf : 0 < tf f) :
    idf * sat k1 (w f * tf f / Bn (bf f) (avg f) (len f)) ≤ bm25fTerm k1 idf w bf avg len tf := by
  unfold bm25fTerm
  apply mul_le_mul_of_nonneg_left _ hidf
  have := hB f hf
  have := hw f
  exact sat_mono hk (by positivity) (field_le_pseudoTf hw hB f hf)

/-- L2 의 BM25F+ 판: 하한에 δ 가 더해진다. -/
theorem bm25fPlus_field_floor {δ k1 idf : ℝ} (hk : 0 < k1) (hidf : 0 ≤ idf)
    {w bf avg len tf : ι → ℝ} (hw : ∀ g, 0 < w g)
    (hB : ∀ g, 0 < tf g → 0 < Bn (bf g) (avg g) (len g)) (f : ι) (hf : 0 < tf f) :
    idf * (sat k1 (w f * tf f / Bn (bf f) (avg f) (len f)) + δ) ≤
      bm25fPlusTerm δ k1 idf w bf avg len tf := by
  unfold bm25fPlusTerm
  rw [if_pos ⟨f, hf⟩]
  apply mul_le_mul_of_nonneg_left _ hidf
  have := hB f hf
  have := hw f
  have := sat_mono hk (by positivity) (field_le_pseudoTf hw hB f hf)
  linarith

/-- 이미 단어가 있는 필드 f 에 같은 단어를 하나 더하면(길이는 그대로) pseudo-tf 가 `w_f/B_f(d)` 만큼 는다. -/
lemma pseudoTf_add_one [DecidableEq ι] {w bf avg len tf : ι → ℝ} (f : ι) (hf : 0 < tf f) :
    pseudoTf w bf avg len (Function.update tf f (tf f + 1)) =
      pseudoTf w bf avg len tf + w f / Bn (bf f) (avg f) (len f) := by
  unfold pseudoTf
  have hS : univ.filter (fun g => 0 < Function.update tf f (tf f + 1) g) =
      univ.filter (fun g => 0 < tf g) := by
    ext g
    by_cases hg : g = f
    · subst hg
      simp only [mem_filter, mem_univ, true_and, Function.update_self]
      constructor <;> intro _ <;> linarith
    · simp [Function.update_of_ne hg]
  rw [hS]
  have hfS : f ∈ univ.filter (fun g => 0 < tf g) := by simp [hf]
  rw [← add_sum_erase _ _ hfS, ← add_sum_erase _ _ hfS]
  have hrest : ∑ g ∈ (univ.filter (fun g => 0 < tf g)).erase f,
      w g * Function.update tf f (tf f + 1) g / Bn (bf g) (avg g) (len g) =
      ∑ g ∈ (univ.filter (fun g => 0 < tf g)).erase f, w g * tf g / Bn (bf g) (avg g) (len g) := by
    apply sum_congr rfl
    intro g hg
    rw [Function.update_of_ne (ne_of_mem_erase hg)]
  rw [hrest, Function.update_self]
  ring

lemma bm25fPlusTerm_zero (δ k1 idf : ℝ) (w bf avg len : ι → ℝ) :
    bm25fPlusTerm δ k1 idf w bf avg len 0 = 0 := by
  simp [bm25fPlusTerm]

/-- **L1 의 BM25F+ 따름 — 같은 필드 안의 LB2** 두 단어 질의 {q1, q2}(같은 IDF, c_t = 1)를 BM25F+ 문서 점수로 본다.
`tf1`·`tf2` 는 D1·D2 에서 q1 의 필드별 tf, `tfq2` 는 D2′ 에서 q2 의 필드별 tf 다.
- 가정: D1 의 필드 f 에 q1 이 이미 있다(`1 ≤ tf1 f`), D1·D2 에 q2 는 없다, 두 점수가 같다.
- 결론: D1 의 필드 f 에 q1 을 하나 더한 D1′ 은, D2 에 q2 를 처음 넣은 D2′ 보다 낮다.
- 질의어가 아닌 단어를 하나씩 빼서 길이를 맞춘다고 보고, 필드 길이 `len1`·`len2` 는 그대로 둔다.
  t1 은 q1 을 더한 필드 f 에서, t2 는 q2 를 넣은 필드에서 뺀다(필드마다 길이 그대로). 다른 필드에서 빼면
  B_f 가 바뀌어 명제 밖이다.
- D1 의 필드 길이·가중치·`b_f`, D2 의 q1 tf, D2′ 의 q2 tf 는 무엇이든 된다.

범위: 필드 f 에 q1 이 이미 있어야 한다. 다른 필드에만 있던 단어가 필드 f 에 처음 나타나는 경우(필드를 넘는
증분)는 x < a 일 수 있어 이 명제 밖이다. -/
theorem lb2_bm25fplus_same_field [DecidableEq ι] {δ k1 idf : ℝ} (hk : 0 < k1) (hidf : 0 < idf)
    (hδ : (k1 + 1) * (3 - 2 * Real.sqrt 2) ≤ δ) {w bf avg len1 len2 tf1 tf2 tfq2 : ι → ℝ}
    (hw : ∀ g, 0 < w g) (hB1 : ∀ g, 0 < tf1 g → 0 < Bn (bf g) (avg g) (len1 g))
    (hB2 : ∀ g, 0 < tfq2 g → 0 < Bn (bf g) (avg g) (len2 g))
    (f : ι) (hf : 1 ≤ tf1 f) (hq2 : ∃ g, 0 < tfq2 g)
    (heq : bm25fPlusScore univ (fun _ => 1) (fun _ => idf) δ k1 w bf avg len1 ![tf1, 0] =
      bm25fPlusScore univ (fun _ => 1) (fun _ => idf) δ k1 w bf avg len2 ![tf2, 0]) :
    bm25fPlusScore univ (fun _ => 1) (fun _ => idf) δ k1 w bf avg len1
        ![Function.update tf1 f (tf1 f + 1), 0] <
      bm25fPlusScore univ (fun _ => 1) (fun _ => idf) δ k1 w bf avg len2 ![tf2, tfq2] := by
  simp only [bm25fPlusScore, Fin.sum_univ_two, Matrix.cons_val_zero, Matrix.cons_val_one,
    one_mul, bm25fPlusTerm_zero, add_zero] at heq ⊢
  have hf0 : 0 < tf1 f := by linarith
  have hBf := hB1 f hf0
  have hwf := hw f
  -- D1 과 D1′ 의 q1 기여
  have hT1 : bm25fPlusTerm δ k1 idf w bf avg len1 tf1 =
      idf * (sat k1 (pseudoTf w bf avg len1 tf1) + δ) := by
    unfold bm25fPlusTerm; rw [if_pos ⟨f, hf0⟩]
  have hT1' : bm25fPlusTerm δ k1 idf w bf avg len1 (Function.update tf1 f (tf1 f + 1)) =
      idf * (sat k1 (pseudoTf w bf avg len1 tf1 + w f / Bn (bf f) (avg f) (len1 f)) + δ) := by
    unfold bm25fPlusTerm
    rw [if_pos ⟨f, by rw [Function.update_self]; linarith⟩, pseudoTf_add_one f hf0]
  -- D2′ 의 q2 기여는 idf·δ 보다 크다
  obtain ⟨g, hg⟩ := hq2
  have hBg := hB2 g hg
  have hwg := hw g
  have hP2 : 0 < pseudoTf w bf avg len2 tfq2 :=
    lt_of_lt_of_le (by positivity) (field_le_pseudoTf hw hB2 g hg)
  have hTq : bm25fPlusTerm δ k1 idf w bf avg len2 tfq2 =
      idf * (sat k1 (pseudoTf w bf avg len2 tfq2) + δ) := by
    unfold bm25fPlusTerm; rw [if_pos ⟨g, hg⟩]
  -- L1
  have ha : 0 < w f / Bn (bf f) (avg f) (len1 f) := div_pos hwf hBf
  have hxa : w f / Bn (bf f) (avg f) (len1 f) ≤ pseudoTf w bf avg len1 tf1 := by
    have h1 : w f / Bn (bf f) (avg f) (len1 f) ≤ w f * tf1 f / Bn (bf f) (avg f) (len1 f) := by
      apply div_le_div_of_nonneg_right _ hBf.le
      nlinarith
    exact le_trans h1 (field_le_pseudoTf hw hB1 f hf0)
  have hincr := sat_incr_le hk ha hxa
  have hsy := sat_pos hk hP2
  rw [hT1', hTq]
  rw [hT1] at heq
  have h1 := mul_le_mul_of_nonneg_left (by linarith : sat k1 (pseudoTf w bf avg len1 tf1 +
      w f / Bn (bf f) (avg f) (len1 f)) + δ ≤ (sat k1 (pseudoTf w bf avg len1 tf1) + δ) + δ) hidf.le
  have h2 := mul_lt_mul_of_pos_left (by linarith : δ < sat k1 (pseudoTf w bf avg len2 tfq2) + δ) hidf
  nlinarith

end Fields

end Hapax
