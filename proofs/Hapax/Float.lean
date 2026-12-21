import Mathlib

/-!
# f64 반올림과 가지치기 상한

가지치기(MaxScore·블록 MaxScore)는 문서의 f64 최종 점수 `S` 를 다 내기 전에 상한 `U` 와 문턱 θ 를 견줘 자른다.
`Ranking.lean` 의 `prune_daat`·`prune_strict` 는 `S ≤ U` 를 가정한다(`hub`). 이 파일은 그 가정을 f64 코드에
잇는다: 반올림 모형 아래에서, 질의 순서로 더한 최종 점수가 아무 순서·아무 모양으로 더한 상한 합에 여유
`m = 1 + 2⁻⁴⁰` 를 곱해 반올림한 값 이하다(`score_le_upper_f64`).

코드는 `crates/hapax-core/src/search.rs`(`Bm25::norm`·`Bm25::term_score`·`Bm25Plus::term_score`)와
`crates/hapax-core/src/search/bounds.rs`(`upper`·`MARGIN`·`MAX_PRUNE_TERMS`) 다.

모형(`Rnd u`)은 f64 의 가장 가까운 값 반올림을 실수 위 함수 `r` 로 본다. f64 는 u = 2⁻⁵³ 이다.
- (A1) 음 아닌 결과에서 `|r x − x| ≤ u·x`. f64 에서는 정상 범위에서만 맞다. 그 범위는 (A4) 가 준다.
- (A2) `r` 은 단조다.
- (A3) 코드가 쓴 순서대로 연산마다 `r` 을 한 번 씌운다. 곱셈과 덧셈을 FMA 로 합치지 않는다.
- (A4) 상한 사슬(단어 몫·합·`upper`)의 값에 서브노멀·넘침이 없다. 서브노멀이 생길 수 있는 곳은 norm 계산
  안뿐이다: b 가 서브노멀이면 `b * (dl / avgdl)`, k1 이 서브노멀이면 norm 자체. norm 에는 (A2) 만 쓴다 —
  `flNorm_mono` 는 아무 단조 함수 `r` 에 대해 서므로 실제 f64 반올림(서브노멀 포함)에 그대로 쓴다. norm 값은
  몫 사슬에 주어진 실수 n·M 으로 들어간다.

모형과 코드를 잇는 것: 정상 범위에서는 f64 반올림이고 그 밖에서는 항등인 함수는 단조이고 `Rnd 2⁻⁵³` 다.
(A4) 아래에서 사슬의 값은 모두 정상 범위라 그 값들에서 f64 반올림과 같다. 그래서 그 함수를 `R` 로 넣은 정리가
f64 코드가 낸 값에 대한 명제가 된다.

묶음
1. 모형과 기본 부등식, ρ = (1 + u)/(1 − u).
2. 덧셈 나무의 합 오차(아무 모양·아무 순서). 0 에서 시작하는 왼쪽 접기(엔진의 최종 점수)는 그 따름이다.
3. 단어 몫: 실수 꼭짓점 `q_corner_le`, f64 몫의 꼭짓점 상한(BM25 ρ⁴, BM25+ ρ⁵), norm 의 단조성.
4. 문서 점수 ≤ 여유 상한(`score_le_upper`), 여유 2⁻⁴⁰ 의 충분성(`margin_suffices`).
-/

noncomputable section

namespace Hapax

/-! ## 1. 반올림 모형 -/

/-- 반올림 모형. `r` 은 f64 연산 결과(실수값)를 f64 로 반올림하는 일을 실수 위 함수로 본 것이다. -/
structure Rnd (u : ℝ) where
  /-- 반올림 -/
  r : ℝ → ℝ
  /-- (A2) 단조 -/
  mono : Monotone r
  /-- (A1) 음 아닌 결과의 상대 오차 -/
  rel : ∀ x, 0 ≤ x → |r x - x| ≤ u * x

/-- ρ = (1 + u)/(1 − u): 한 번 위로, 한 번 아래로 반올림한 두 값의 비의 상한. -/
def rho (u : ℝ) : ℝ := (1 + u) / (1 - u)

namespace Rnd

variable {u : ℝ} (R : Rnd u)

theorem r_le {x : ℝ} (hx : 0 ≤ x) : R.r x ≤ (1 + u) * x := by
  have h := (abs_le.mp (R.rel x hx)).2
  linarith

theorem le_r {x : ℝ} (hx : 0 ≤ x) : (1 - u) * x ≤ R.r x := by
  have h := (abs_le.mp (R.rel x hx)).1
  linarith

theorem r_nonneg (hu : u ≤ 1) {x : ℝ} (hx : 0 ≤ x) : 0 ≤ R.r x :=
  le_trans (mul_nonneg (by linarith) hx) (R.le_r hx)

theorem r_pos (hu : u < 1) {x : ℝ} (hx : 0 < x) : 0 < R.r x :=
  lt_of_lt_of_le (mul_pos (by linarith) hx) (R.le_r hx.le)

end Rnd

theorem one_le_rho {u : ℝ} (hu0 : 0 ≤ u) (hu1 : u < 1) : 1 ≤ rho u := by
  unfold rho
  rw [le_div_iff₀ (by linarith)]
  linarith

theorem rho_mul {u : ℝ} (hu1 : u < 1) : rho u * (1 - u) = 1 + u := by
  unfold rho
  have : (1 : ℝ) - u ≠ 0 := by linarith
  field_simp

theorem rho_pow_nonneg {u : ℝ} (hu0 : 0 ≤ u) (hu1 : u < 1) (e : ℕ) : 0 ≤ rho u ^ e :=
  pow_nonneg (le_trans zero_le_one (one_le_rho hu0 hu1)) e

/-- 그대로 지배하면(`s ≤ v`) 아무 ρ 지수로도 지배한다. 짧은 목록의 실제 최댓값, 이미 계산한 몫이 이 경우다. -/
theorem le_rho_pow_mul {u s v : ℝ} (hu0 : 0 ≤ u) (hu1 : u < 1) (hv : 0 ≤ v) (h : s ≤ v) (e : ℕ) :
    s ≤ rho u ^ e * v :=
  le_trans h (le_mul_of_one_le_left hv (one_le_pow₀ (one_le_rho hu0 hu1)))

/-- 지수가 작은 지배는 큰 지수로도 지배다(BM25 의 ρ⁴ 를 BM25+ 의 ρ⁵ 자리에 쓸 때). -/
theorem rho_pow_mul_mono {u v : ℝ} (hu0 : 0 ≤ u) (hu1 : u < 1) (hv : 0 ≤ v) {e e' : ℕ}
    (h : e ≤ e') : rho u ^ e * v ≤ rho u ^ e' * v :=
  mul_le_mul_of_nonneg_right (pow_le_pow_right₀ (one_le_rho hu0 hu1) h) hv

/-! ## 2. 덧셈 나무의 합 오차

가지치기 비교의 합은 질의 순서가 아닐 수 있다. 예: 미리 더한 비필수 상한 누적 + 필수 부분합. 그래서 아무
이진 덧셈 나무를 덮는다. 잎은 이미 계산한 f64 값(단어 몫, 꼭짓점 상한, 미리 더한 누적 등)이고, 안쪽 마디마다
덧셈 한 번과 반올림 한 번이 있다. 잎이 `nodes + 1` 개다(`length_leaves`). -/

/-- 덧셈 나무 -/
inductive STree where
  | leaf (x : ℝ)
  | node (l r : STree)

namespace STree

/-- 실수 합 -/
def sum : STree → ℝ
  | leaf x => x
  | node l r => l.sum + r.sum

/-- 잎(왼쪽부터) -/
def leaves : STree → List ℝ
  | leaf x => [x]
  | node l r => l.leaves ++ r.leaves

/-- 덧셈 수(안쪽 마디 수) -/
def nodes : STree → ℕ
  | leaf _ => 0
  | node l r => l.nodes + r.nodes + 1

/-- 마디마다 반올림한 합. f64 로 이 나무 꼴대로 더한 값이다. -/
def fl {u : ℝ} (R : Rnd u) : STree → ℝ
  | leaf x => x
  | node l r => R.r (fl R l + fl R r)

theorem sum_eq (t : STree) : t.sum = t.leaves.sum := by
  induction t with
  | leaf x => simp [sum, leaves]
  | node l r ihl ihr => simp [sum, leaves, ihl, ihr, List.sum_append]

/-- 잎 수 = 덧셈 수 + 1 -/
theorem length_leaves (t : STree) : t.leaves.length = t.nodes + 1 := by
  induction t with
  | leaf x => simp [leaves, nodes]
  | node l r ihl ihr => simp only [leaves, nodes, List.length_append, ihl, ihr]; omega

theorem sum_nonneg {t : STree} (h : ∀ x ∈ t.leaves, 0 ≤ x) : 0 ≤ t.sum := by
  rw [sum_eq]; exact List.sum_nonneg h

theorem fl_nonneg {u : ℝ} (R : Rnd u) (hu : u ≤ 1) {t : STree} (h : ∀ x ∈ t.leaves, 0 ≤ x) :
    0 ≤ t.fl R := by
  induction t with
  | leaf x => exact h x (by simp [leaves])
  | node l r ihl ihr =>
    simp only [leaves, List.mem_append] at h
    exact R.r_nonneg hu
      (add_nonneg (ihl fun x hx => h x (Or.inl hx)) (ihr fun x hx => h x (Or.inr hx)))

/-- 위쪽: 음 아닌 잎을 아무 나무 꼴로 더한 f64 합은 `(1 + u)^(잎 수 − 1)·Σ` 이하다. -/
theorem fl_le {u : ℝ} (R : Rnd u) (hu0 : 0 ≤ u) (hu1 : u ≤ 1) {t : STree}
    (h : ∀ x ∈ t.leaves, 0 ≤ x) : t.fl R ≤ (1 + u) ^ t.nodes * t.sum := by
  induction t with
  | leaf x => simp [fl, nodes, sum]
  | node l r ihl ihr =>
    simp only [leaves, List.mem_append] at h
    have hl : ∀ x ∈ l.leaves, 0 ≤ x := fun x hx => h x (Or.inl hx)
    have hr : ∀ x ∈ r.leaves, 0 ≤ x := fun x hx => h x (Or.inr hx)
    have h1 : (1 : ℝ) ≤ 1 + u := by linarith
    have h0 : (0 : ℝ) ≤ 1 + u := by linarith
    have pl : (1 + u) ^ l.nodes ≤ (1 + u) ^ (l.nodes + r.nodes) := pow_le_pow_right₀ h1 (by omega)
    have pr : (1 + u) ^ r.nodes ≤ (1 + u) ^ (l.nodes + r.nodes) := pow_le_pow_right₀ h1 (by omega)
    have sl := sum_nonneg hl
    have sr := sum_nonneg hr
    have fl0 := fl_nonneg R hu1 hl
    have fr0 := fl_nonneg R hu1 hr
    calc (node l r).fl R = R.r (l.fl R + r.fl R) := rfl
      _ ≤ (1 + u) * (l.fl R + r.fl R) := R.r_le (add_nonneg fl0 fr0)
      _ ≤ (1 + u) * ((1 + u) ^ l.nodes * l.sum + (1 + u) ^ r.nodes * r.sum) :=
          mul_le_mul_of_nonneg_left (add_le_add (ihl hl) (ihr hr)) h0
      _ ≤ (1 + u) * ((1 + u) ^ (l.nodes + r.nodes) * l.sum
            + (1 + u) ^ (l.nodes + r.nodes) * r.sum) :=
          mul_le_mul_of_nonneg_left
            (add_le_add (mul_le_mul_of_nonneg_right pl sl) (mul_le_mul_of_nonneg_right pr sr)) h0
      _ = (1 + u) ^ (node l r).nodes * (node l r).sum := by
          simp only [nodes, sum]; ring

/-- 아래쪽: 음 아닌 잎을 아무 나무 꼴로 더한 f64 합은 `(1 − u)^(잎 수 − 1)·Σ` 이상이다. -/
theorem fl_ge {u : ℝ} (R : Rnd u) (hu0 : 0 ≤ u) (hu1 : u ≤ 1) {t : STree}
    (h : ∀ x ∈ t.leaves, 0 ≤ x) : (1 - u) ^ t.nodes * t.sum ≤ t.fl R := by
  induction t with
  | leaf x => simp [fl, nodes, sum]
  | node l r ihl ihr =>
    simp only [leaves, List.mem_append] at h
    have hl : ∀ x ∈ l.leaves, 0 ≤ x := fun x hx => h x (Or.inl hx)
    have hr : ∀ x ∈ r.leaves, 0 ≤ x := fun x hx => h x (Or.inr hx)
    have a0 : (0 : ℝ) ≤ 1 - u := by linarith
    have a1 : (1 : ℝ) - u ≤ 1 := by linarith
    have pl : (1 - u) ^ (l.nodes + r.nodes) ≤ (1 - u) ^ l.nodes :=
      pow_le_pow_of_le_one a0 a1 (by omega)
    have pr : (1 - u) ^ (l.nodes + r.nodes) ≤ (1 - u) ^ r.nodes :=
      pow_le_pow_of_le_one a0 a1 (by omega)
    have sl := sum_nonneg hl
    have sr := sum_nonneg hr
    have fl0 := fl_nonneg R hu1 hl
    have fr0 := fl_nonneg R hu1 hr
    calc (1 - u) ^ (node l r).nodes * (node l r).sum
        = (1 - u) * ((1 - u) ^ (l.nodes + r.nodes) * l.sum
            + (1 - u) ^ (l.nodes + r.nodes) * r.sum) := by
          simp only [nodes, sum]; ring
      _ ≤ (1 - u) * ((1 - u) ^ l.nodes * l.sum + (1 - u) ^ r.nodes * r.sum) :=
          mul_le_mul_of_nonneg_left
            (add_le_add (mul_le_mul_of_nonneg_right pl sl) (mul_le_mul_of_nonneg_right pr sr)) a0
      _ ≤ (1 - u) * (l.fl R + r.fl R) :=
          mul_le_mul_of_nonneg_left (add_le_add (ihl hl) (ihr hr)) a0
      _ ≤ R.r (l.fl R + r.fl R) := R.le_r (add_nonneg fl0 fr0)

/-- `t` 에 `xs` 를 왼쪽부터 하나씩 더하는 나무 -/
def foldTree : STree → List ℝ → STree
  | t, [] => t
  | t, x :: xs => foldTree (node t (leaf x)) xs

theorem fl_foldTree {u : ℝ} (R : Rnd u) (t : STree) (xs : List ℝ) :
    (foldTree t xs).fl R = xs.foldl (fun a x => R.r (a + x)) (t.fl R) := by
  induction xs generalizing t with
  | nil => rfl
  | cons x xs ih => simp only [foldTree, List.foldl_cons]; rw [ih]; rfl

theorem nodes_foldTree (t : STree) (xs : List ℝ) :
    (foldTree t xs).nodes = t.nodes + xs.length := by
  induction xs generalizing t with
  | nil => simp [foldTree]
  | cons x xs ih => simp only [foldTree, ih, nodes, List.length_cons]; omega

theorem leaves_foldTree (t : STree) (xs : List ℝ) :
    (foldTree t xs).leaves = t.leaves ++ xs := by
  induction xs generalizing t with
  | nil => simp [foldTree]
  | cons x xs ih => simp [foldTree, ih, leaves]

theorem sum_foldTree (t : STree) (xs : List ℝ) : (foldTree t xs).sum = t.sum + xs.sum := by
  rw [sum_eq, sum_eq, leaves_foldTree, List.sum_append]

end STree

namespace Rnd

variable {u : ℝ} (R : Rnd u)

/-- 엔진의 최종 점수: 0 에서 시작해 질의 순서(처음 나온 순서)로 그 문서에 있는 단어의 몫을 더한다
(`search.rs` 의 누적기 `*slot += score`, 가지치기의 `final_score`). 0 + x 도 한 번 반올림으로 센다
— 모형은 `r (0 + x) = x` 를 보장하지 않는다. -/
def flSum (xs : List ℝ) : ℝ := xs.foldl (fun a x => R.r (a + x)) 0

/-- 왼쪽 접기는 잎 `0` 에 하나씩 붙인 나무다. 덧셈 수는 `xs.length` 다. -/
theorem flSum_eq_fl (xs : List ℝ) : R.flSum xs = (STree.foldTree (.leaf 0) xs).fl R := by
  rw [STree.fl_foldTree]; rfl

theorem flSum_nonneg (hu1 : u ≤ 1) {xs : List ℝ} (h : ∀ x ∈ xs, 0 ≤ x) : 0 ≤ R.flSum xs := by
  rw [flSum_eq_fl]
  apply STree.fl_nonneg R hu1
  intro x hx
  simp only [STree.leaves_foldTree, STree.leaves, List.mem_append, List.mem_singleton] at hx
  rcases hx with rfl | hx
  · exact le_refl 0
  · exact h x hx

/-- 왼쪽 접기의 위쪽(설계 6.2 의 `flSum_le`). -/
theorem flSum_le (hu0 : 0 ≤ u) (hu1 : u ≤ 1) {xs : List ℝ} (h : ∀ x ∈ xs, 0 ≤ x) :
    R.flSum xs ≤ (1 + u) ^ xs.length * xs.sum := by
  have hl : ∀ x ∈ (STree.foldTree (.leaf 0) xs).leaves, 0 ≤ x := by
    intro x hx
    simp only [STree.leaves_foldTree, STree.leaves, List.mem_append, List.mem_singleton] at hx
    rcases hx with rfl | hx
    · exact le_refl 0
    · exact h x hx
  have := STree.fl_le R hu0 hu1 hl
  rw [STree.nodes_foldTree, STree.sum_foldTree] at this
  simpa [flSum_eq_fl, STree.nodes, STree.sum] using this

/-- 왼쪽 접기의 아래쪽(설계 6.2 의 `flSum_ge`). -/
theorem flSum_ge (hu0 : 0 ≤ u) (hu1 : u ≤ 1) {xs : List ℝ} (h : ∀ x ∈ xs, 0 ≤ x) :
    (1 - u) ^ xs.length * xs.sum ≤ R.flSum xs := by
  have hl : ∀ x ∈ (STree.foldTree (.leaf 0) xs).leaves, 0 ≤ x := by
    intro x hx
    simp only [STree.leaves_foldTree, STree.leaves, List.mem_append, List.mem_singleton] at hx
    rcases hx with rfl | hx
    · exact le_refl 0
    · exact h x hx
  have := STree.fl_ge R hu0 hu1 hl
  rw [STree.nodes_foldTree, STree.sum_foldTree] at this
  simpa [flSum_eq_fl, STree.nodes, STree.sum] using this

end Rnd

/-! ## 3. 단어 몫

코드의 단어 몫(`Bm25::term_score`)은 `weight * ((tf * (k1 + 1.0)) / (tf + norm))` 이다. `a = fl(k1 + 1)`,
`n = norm` 은 같은 f64 값을 엔진과 상한이 함께 쓰므로 모형에서는 주어진 실수다. 반올림은 곱셈·덧셈·나눗셈·곱셈의
네 번이다. BM25+ 는 `weight * (q + δ)` 라 덧셈이 하나 더 있다. -/

/-- 꼭짓점(실수): 0 < tf ≤ T, 0 ≤ M ≤ n, 0 ≤ a 이면 `tf·a/(tf + n) ≤ T·a/(T + M)`. (T, M) 은 블록의
(max tf, min norm) 이고 서로 다른 문서에서 올 수 있다. -/
theorem q_corner_le {a tf T n M : ℝ} (ha : 0 ≤ a) (htf : 0 < tf) (hT : tf ≤ T) (hM : 0 ≤ M)
    (hn : M ≤ n) : tf * a / (tf + n) ≤ T * a / (T + M) := by
  have h1 : 0 < tf + n := by linarith
  have h2 : 0 < T + M := by linarith
  rw [div_le_div_iff₀ h1 h2]
  have h3 : tf * M ≤ T * n := mul_le_mul hT hn hM (by linarith)
  nlinarith [mul_le_mul_of_nonneg_left h3 ha]

namespace Rnd

variable {u : ℝ} (R : Rnd u)

/-- f64 몫의 괄호 안 `fl(fl(tf·a) / fl(tf + n))` -/
def flQ (a tf n : ℝ) : ℝ := R.r (R.r (tf * a) / R.r (tf + n))

/-- BM25 단어 몫(연산 순서 그대로): `fl(w · fl(fl(tf·a) / fl(tf + n)))`. `search.rs` 의 `Bm25::term_score`. -/
def flTerm (w a tf n : ℝ) : ℝ := R.r (w * R.r (R.r (tf * a) / R.r (tf + n)))

/-- BM25+ 단어 몫(연산 순서 그대로): `fl(w · fl(fl(fl(tf·a) / fl(tf + n)) + δ))`.
`search.rs` 의 `Bm25Plus::term_score`. -/
def flTermPlus (w a δ tf n : ℝ) : ℝ := R.r (w * R.r (R.r (R.r (tf * a) / R.r (tf + n)) + δ))

theorem flTerm_eq (w a tf n : ℝ) : R.flTerm w a tf n = R.r (w * R.flQ a tf n) := rfl

theorem flTermPlus_eq (w a δ tf n : ℝ) :
    R.flTermPlus w a δ tf n = R.r (w * R.r (R.flQ a tf n + δ)) := rfl

theorem flQ_nonneg (hu1 : u < 1) {a tf n : ℝ} (ha : 0 ≤ a) (htf : 0 < tf) (hn : 0 ≤ n) :
    0 ≤ R.flQ a tf n :=
  R.r_nonneg hu1.le (div_nonneg (R.r_nonneg hu1.le (mul_nonneg htf.le ha))
    (R.r_pos hu1 (by linarith : 0 < tf + n)).le)

theorem flQ_le (hu0 : 0 ≤ u) (hu1 : u < 1) {a tf n : ℝ} (ha : 0 ≤ a) (htf : 0 < tf)
    (hn : 0 ≤ n) : R.flQ a tf n ≤ (1 + u) ^ 2 / (1 - u) * (tf * a / (tf + n)) := by
  have hs : 0 < tf + n := by linarith
  have hp : 0 ≤ tf * a := mul_nonneg htf.le ha
  have hv : 0 < 1 - u := by linarith
  have hD : (1 - u) * (tf + n) ≤ R.r (tf + n) := R.le_r hs.le
  have hD0 : 0 < (1 - u) * (tf + n) := mul_pos hv hs
  have hP : R.r (tf * a) ≤ (1 + u) * (tf * a) := R.r_le hp
  have hP0 : 0 ≤ R.r (tf * a) := R.r_nonneg hu1.le hp
  have hdiv : R.r (tf * a) / R.r (tf + n) ≤ (1 + u) * (tf * a) / ((1 - u) * (tf + n)) :=
    div_le_div₀ (by nlinarith) hP hD0 hD
  have hq0 : 0 ≤ R.r (tf * a) / R.r (tf + n) := div_nonneg hP0 (le_trans hD0.le hD)
  calc R.flQ a tf n ≤ (1 + u) * (R.r (tf * a) / R.r (tf + n)) := R.r_le hq0
    _ ≤ (1 + u) * ((1 + u) * (tf * a) / ((1 - u) * (tf + n))) :=
        mul_le_mul_of_nonneg_left hdiv (by linarith)
    _ = (1 + u) ^ 2 / (1 - u) * (tf * a / (tf + n)) := by
        field_simp

theorem flQ_ge (hu0 : 0 ≤ u) (hu1 : u < 1) {a tf n : ℝ} (ha : 0 ≤ a) (htf : 0 < tf)
    (hn : 0 ≤ n) : (1 - u) ^ 2 / (1 + u) * (tf * a / (tf + n)) ≤ R.flQ a tf n := by
  have hs : 0 < tf + n := by linarith
  have hp : 0 ≤ tf * a := mul_nonneg htf.le ha
  have hv : 0 ≤ 1 - u := by linarith
  have hD : R.r (tf + n) ≤ (1 + u) * (tf + n) := R.r_le hs.le
  have hD0 : 0 < R.r (tf + n) := R.r_pos hu1 hs
  have hP : (1 - u) * (tf * a) ≤ R.r (tf * a) := R.le_r hp
  have hP0 : 0 ≤ R.r (tf * a) := R.r_nonneg hu1.le hp
  have hdiv : (1 - u) * (tf * a) / ((1 + u) * (tf + n)) ≤ R.r (tf * a) / R.r (tf + n) :=
    div_le_div₀ hP0 hP hD0 hD
  have hq0 : 0 ≤ R.r (tf * a) / R.r (tf + n) := div_nonneg hP0 hD0.le
  calc (1 - u) ^ 2 / (1 + u) * (tf * a / (tf + n))
      = (1 - u) * ((1 - u) * (tf * a) / ((1 + u) * (tf + n))) := by
        have : (1 : ℝ) + u ≠ 0 := by linarith
        field_simp
    _ ≤ (1 - u) * (R.r (tf * a) / R.r (tf + n)) := mul_le_mul_of_nonneg_left hdiv hv
    _ ≤ R.flQ a tf n := R.le_r hq0

/-- BM25 몫의 위쪽: `flTerm ≤ (1 + u)³/(1 − u) · w·q`. -/
theorem flTerm_le (hu0 : 0 ≤ u) (hu1 : u < 1) {w a tf n : ℝ} (hw : 0 ≤ w) (ha : 0 ≤ a)
    (htf : 0 < tf) (hn : 0 ≤ n) :
    R.flTerm w a tf n ≤ (1 + u) ^ 3 / (1 - u) * (w * (tf * a / (tf + n))) := by
  rw [flTerm_eq]
  have hQ := R.flQ_le hu0 hu1 ha htf hn
  have hQ0 := R.flQ_nonneg hu1 ha htf hn
  calc R.r (w * R.flQ a tf n) ≤ (1 + u) * (w * R.flQ a tf n) := R.r_le (mul_nonneg hw hQ0)
    _ ≤ (1 + u) * (w * ((1 + u) ^ 2 / (1 - u) * (tf * a / (tf + n)))) :=
        mul_le_mul_of_nonneg_left (mul_le_mul_of_nonneg_left hQ hw) (by linarith)
    _ = (1 + u) ^ 3 / (1 - u) * (w * (tf * a / (tf + n))) := by ring

/-- BM25 몫의 아래쪽: `(1 − u)³/(1 + u) · w·q ≤ flTerm`. -/
theorem flTerm_ge (hu0 : 0 ≤ u) (hu1 : u < 1) {w a tf n : ℝ} (hw : 0 ≤ w) (ha : 0 ≤ a)
    (htf : 0 < tf) (hn : 0 ≤ n) :
    (1 - u) ^ 3 / (1 + u) * (w * (tf * a / (tf + n))) ≤ R.flTerm w a tf n := by
  rw [flTerm_eq]
  have hQ := R.flQ_ge hu0 hu1 ha htf hn
  have hQ0 := R.flQ_nonneg hu1 ha htf hn
  calc (1 - u) ^ 3 / (1 + u) * (w * (tf * a / (tf + n)))
      = (1 - u) * (w * ((1 - u) ^ 2 / (1 + u) * (tf * a / (tf + n)))) := by ring
    _ ≤ (1 - u) * (w * R.flQ a tf n) :=
        mul_le_mul_of_nonneg_left (mul_le_mul_of_nonneg_left hQ hw) (by linarith)
    _ ≤ R.r (w * R.flQ a tf n) := R.le_r (mul_nonneg hw hQ0)

/-- BM25 꼭짓점 상한(f64): 블록 안 문서의 몫은 꼭짓점 (T, M) 으로 같은 함수로 계산한 값의 ρ⁴ 배 이하다.
코드의 `bounds::Bounds::corner` 가 `term_score(w, T, norm(M_dl))` 를 낸다. M 이 블록 안 모든 문서의 norm
이하라는 것은 `flNorm_mono`(실제 f64 반올림으로)가 준다. -/
theorem flTerm_le_corner (hu0 : 0 ≤ u) (hu1 : u < 1) {w a tf n T M : ℝ} (hw : 0 ≤ w)
    (ha : 0 ≤ a) (htf : 0 < tf) (hT : tf ≤ T) (hM : 0 ≤ M) (hn : M ≤ n) :
    R.flTerm w a tf n ≤ rho u ^ 4 * R.flTerm w a T M := by
  have hT0 : 0 < T := lt_of_lt_of_le htf hT
  have hp : 0 < 1 + u := by linarith
  have hv : 0 < 1 - u := by linarith
  have h1 := R.flTerm_le hu0 hu1 hw ha htf (le_trans hM hn)
  have h2 := R.flTerm_ge hu0 hu1 hw ha hT0 hM
  have hc := q_corner_le ha htf hT hM hn
  have hρ : 0 ≤ rho u ^ 4 := rho_pow_nonneg hu0 hu1 4
  calc R.flTerm w a tf n ≤ (1 + u) ^ 3 / (1 - u) * (w * (tf * a / (tf + n))) := h1
    _ ≤ (1 + u) ^ 3 / (1 - u) * (w * (T * a / (T + M))) :=
        mul_le_mul_of_nonneg_left (mul_le_mul_of_nonneg_left hc hw) (by positivity)
    _ = rho u ^ 4 * ((1 - u) ^ 3 / (1 + u) * (w * (T * a / (T + M)))) := by
        unfold rho
        field_simp
    _ ≤ rho u ^ 4 * R.flTerm w a T M := mul_le_mul_of_nonneg_left h2 hρ

/-- BM25+ 몫의 위쪽: `flTermPlus ≤ (1 + u)⁴/(1 − u) · w·(q + δ)`. -/
theorem flTermPlus_le (hu0 : 0 ≤ u) (hu1 : u < 1) {w a δ tf n : ℝ} (hw : 0 ≤ w) (ha : 0 ≤ a)
    (hδ : 0 ≤ δ) (htf : 0 < tf) (hn : 0 ≤ n) :
    R.flTermPlus w a δ tf n ≤ (1 + u) ^ 4 / (1 - u) * (w * (tf * a / (tf + n) + δ)) := by
  rw [flTermPlus_eq]
  have hv : 0 < 1 - u := by linarith
  have hq : 0 ≤ tf * a / (tf + n) := div_nonneg (mul_nonneg htf.le ha) (by linarith)
  have hQ := R.flQ_le hu0 hu1 ha htf hn
  have hQ0 := R.flQ_nonneg hu1 ha htf hn
  have hc1 : 1 ≤ (1 + u) ^ 2 / (1 - u) := by
    rw [le_div_iff₀ hv]; nlinarith
  -- Q + δ ≤ c·(q + δ), c = (1 + u)²/(1 − u) ≥ 1
  have hQδ : R.flQ a tf n + δ ≤ (1 + u) ^ 2 / (1 - u) * (tf * a / (tf + n) + δ) := by
    have : δ ≤ (1 + u) ^ 2 / (1 - u) * δ := le_mul_of_one_le_left hδ hc1
    rw [mul_add]; linarith
  have hV : R.r (R.flQ a tf n + δ) ≤ (1 + u) * ((1 + u) ^ 2 / (1 - u) * (tf * a / (tf + n) + δ)) :=
    le_trans (R.r_le (add_nonneg hQ0 hδ)) (mul_le_mul_of_nonneg_left hQδ (by linarith))
  have hV0 : 0 ≤ R.r (R.flQ a tf n + δ) := R.r_nonneg hu1.le (add_nonneg hQ0 hδ)
  calc R.r (w * R.r (R.flQ a tf n + δ)) ≤ (1 + u) * (w * R.r (R.flQ a tf n + δ)) :=
        R.r_le (mul_nonneg hw hV0)
    _ ≤ (1 + u) * (w * ((1 + u) * ((1 + u) ^ 2 / (1 - u) * (tf * a / (tf + n) + δ)))) :=
        mul_le_mul_of_nonneg_left (mul_le_mul_of_nonneg_left hV hw) (by linarith)
    _ = (1 + u) ^ 4 / (1 - u) * (w * (tf * a / (tf + n) + δ)) := by ring

/-- BM25+ 몫의 아래쪽: `(1 − u)⁴/(1 + u) · w·(q + δ) ≤ flTermPlus`. -/
theorem flTermPlus_ge (hu0 : 0 ≤ u) (hu1 : u < 1) {w a δ tf n : ℝ} (hw : 0 ≤ w) (ha : 0 ≤ a)
    (hδ : 0 ≤ δ) (htf : 0 < tf) (hn : 0 ≤ n) :
    (1 - u) ^ 4 / (1 + u) * (w * (tf * a / (tf + n) + δ)) ≤ R.flTermPlus w a δ tf n := by
  rw [flTermPlus_eq]
  have hp : 0 < 1 + u := by linarith
  have hv : 0 ≤ 1 - u := by linarith
  have hQ := R.flQ_ge hu0 hu1 ha htf hn
  have hQ0 := R.flQ_nonneg hu1 ha htf hn
  have hc1 : (1 - u) ^ 2 / (1 + u) ≤ 1 := by
    rw [div_le_iff₀ hp]; nlinarith
  -- c'·(q + δ) ≤ Q + δ, c' = (1 − u)²/(1 + u) ≤ 1
  have hQδ : (1 - u) ^ 2 / (1 + u) * (tf * a / (tf + n) + δ) ≤ R.flQ a tf n + δ := by
    have : (1 - u) ^ 2 / (1 + u) * δ ≤ δ := mul_le_of_le_one_left hδ hc1
    rw [mul_add]; linarith
  have hV : (1 - u) * ((1 - u) ^ 2 / (1 + u) * (tf * a / (tf + n) + δ)) ≤ R.r (R.flQ a tf n + δ) :=
    le_trans (mul_le_mul_of_nonneg_left hQδ hv) (R.le_r (add_nonneg hQ0 hδ))
  have hV0 : 0 ≤ R.r (R.flQ a tf n + δ) := R.r_nonneg hu1.le (add_nonneg hQ0 hδ)
  calc (1 - u) ^ 4 / (1 + u) * (w * (tf * a / (tf + n) + δ))
      = (1 - u) * (w * ((1 - u) * ((1 - u) ^ 2 / (1 + u) * (tf * a / (tf + n) + δ)))) := by ring
    _ ≤ (1 - u) * (w * R.r (R.flQ a tf n + δ)) :=
        mul_le_mul_of_nonneg_left (mul_le_mul_of_nonneg_left hV hw) hv
    _ ≤ R.r (w * R.r (R.flQ a tf n + δ)) := R.le_r (mul_nonneg hw hV0)

/-- BM25+ 꼭짓점 상한(f64): 덧셈 하나가 더 있어 ρ⁵ 다. δ 는 질의 때 들어가는 같은 값이다. -/
theorem flTermPlus_le_corner (hu0 : 0 ≤ u) (hu1 : u < 1) {w a δ tf n T M : ℝ} (hw : 0 ≤ w)
    (ha : 0 ≤ a) (hδ : 0 ≤ δ) (htf : 0 < tf) (hT : tf ≤ T) (hM : 0 ≤ M) (hn : M ≤ n) :
    R.flTermPlus w a δ tf n ≤ rho u ^ 5 * R.flTermPlus w a δ T M := by
  have hT0 : 0 < T := lt_of_lt_of_le htf hT
  have hp : 0 < 1 + u := by linarith
  have hv : 0 < 1 - u := by linarith
  have h1 := R.flTermPlus_le hu0 hu1 hw ha hδ htf (le_trans hM hn)
  have h2 := R.flTermPlus_ge hu0 hu1 hw ha hδ hT0 hM
  have hc : tf * a / (tf + n) + δ ≤ T * a / (T + M) + δ := by
    have := q_corner_le ha htf hT hM hn; linarith
  have hρ : 0 ≤ rho u ^ 5 := rho_pow_nonneg hu0 hu1 5
  calc R.flTermPlus w a δ tf n ≤ (1 + u) ^ 4 / (1 - u) * (w * (tf * a / (tf + n) + δ)) := h1
    _ ≤ (1 + u) ^ 4 / (1 - u) * (w * (T * a / (T + M) + δ)) :=
        mul_le_mul_of_nonneg_left (mul_le_mul_of_nonneg_left hc hw) (by positivity)
    _ = rho u ^ 5 * ((1 - u) ^ 4 / (1 + u) * (w * (T * a / (T + M) + δ))) := by
        unfold rho
        field_simp
    _ ≤ rho u ^ 5 * R.flTermPlus w a δ T M := mul_le_mul_of_nonneg_left h2 hρ

end Rnd

/-- 길이 정규화(연산 순서 그대로): `r(k1 · r(r(1 − b) + r(b · r(dl / avgdl))))`. `search.rs` 의 `Bm25::norm`.
반올림 `r` 은 아무 함수로 받는다 — `Rnd` 가 아니어도 된다(`flNorm_mono`). -/
def flNorm (r : ℝ → ℝ) (k1 b avgdl dl : ℝ) : ℝ :=
  r (k1 * r (r (1 - b) + r (b * r (dl / avgdl))))

/-- norm 은 dl 에 단조다(0 ≤ k1, 0 ≤ b, 0 ≤ avgdl). 반올림 `r` 에 요구하는 것은 단조성 (A2) 하나뿐이다
(상대 오차 (A1) 은 쓰지 않는다). 그래서 실제 f64 반올림(서브노멀·0 으로 내림 포함)에 그대로 쓴다: b 나 k1 이
서브노멀이어도 맞는다. 블록의 min dl 로 계산한 `M = flNorm r k1 b avgdl (min dl)` 이 블록 안 모든 문서의
`n_d = flNorm r k1 b avgdl dl_d` 이하다. -/
theorem flNorm_mono (r : ℝ → ℝ) (hr : Monotone r) {k1 b avgdl : ℝ} (hk1 : 0 ≤ k1) (hb : 0 ≤ b)
    (havg : 0 ≤ avgdl) : Monotone (flNorm r k1 b avgdl) := by
  intro x y hxy
  unfold flNorm
  apply hr
  apply mul_le_mul_of_nonneg_left _ hk1
  apply hr
  apply add_le_add le_rfl
  apply hr
  apply mul_le_mul_of_nonneg_left _ hb
  apply hr
  exact div_le_div_of_nonneg_right hxy havg

/-! ## 4. 문서 점수 ≤ 여유 상한 -/

/-- 단어마다 지배하면(`s_i ≤ c·v_i`) 합도 지배한다. -/
theorem sum_le_of_forall₂ {c : ℝ} {ss vs : List ℝ} (h : List.Forall₂ (fun s v => s ≤ c * v) ss vs) :
    ss.sum ≤ c * vs.sum := by
  induction h with
  | nil => simp
  | cons hsv _ ih => simp only [List.sum_cons]; rw [mul_add]; exact add_le_add hsv ih

/-- 상한 나무에는 문서에 없는 단어의 잎(또는 0)이 더 있을 수 있고 순서도 다를 수 있다. 음 아닌 잎을 더하면
합은 줄지 않는다. -/
theorem sum_le_of_subperm {vs ws : List ℝ} (h : vs.Subperm ws) (hw : ∀ x ∈ ws, 0 ≤ x) :
    vs.sum ≤ ws.sum := by
  obtain ⟨l, hp, hs⟩ := h
  rw [← hp.sum_eq]
  exact hs.sum_le_sum hw

/-- 단어별 지배에서 상한 나무의 합 지배로: 문서에 있는 단어의 몫 `ss`(질의 순서)가 상한 나무의 서로 다른 잎
`vs` 에 하나씩 `s ≤ c·v` 로 지배되면 `Σ ss ≤ c·Σ t`. -/
theorem sum_dom {c : ℝ} (hc : 0 ≤ c) {ss vs : List ℝ} {t : STree}
    (h2 : List.Forall₂ (fun s v => s ≤ c * v) ss vs) (hsub : vs.Subperm t.leaves)
    (ht : ∀ x ∈ t.leaves, 0 ≤ x) : ss.sum ≤ c * t.sum := by
  rw [STree.sum_eq]
  exact le_trans (sum_le_of_forall₂ h2) (mul_le_mul_of_nonneg_left (sum_le_of_subperm hsub ht) hc)

/-- 문서 점수 ≤ 여유 상한(일반 u, m). `ss` 는 문서에 있는 단어의 f64 몫(질의 순서)이고 최종 점수는 그 왼쪽 접기
`flSum ss` 다. `t` 는 상한의 덧셈 나무(아무 모양·아무 순서), `t.fl R` 이 f64 상한 합 B 다. 비교에 쓰는 값은
`fl(B·m)` 이다.
- `hlen`·`hnodes`: 최종 점수의 덧셈 수(0 + x 포함)와 상한 합의 덧셈 수가 모두 n 이하.
- `hdom`: 단어별 지배를 더한 것(`sum_dom`). 꼭짓점 상한은 e = 4(BM25)·5(BM25+), 실제 몫·실제 최댓값은 아무 e.
- `hm`: 여유가 ρ^(n+e) 를 덮는다(`rho_pow_le_margin`). -/
theorem score_le_upper {u : ℝ} (R : Rnd u) (hu0 : 0 ≤ u) (hu1 : u < 1) {ss : List ℝ} {t : STree}
    {n e : ℕ} {m : ℝ} (hs : ∀ x ∈ ss, 0 ≤ x) (ht : ∀ x ∈ t.leaves, 0 ≤ x)
    (hlen : ss.length ≤ n) (hnodes : t.nodes ≤ n) (hdom : ss.sum ≤ rho u ^ e * t.sum)
    (hm : rho u ^ (n + e) ≤ m * (1 - u)) : R.flSum ss ≤ R.r (t.fl R * m) := by
  have h1u : (1 : ℝ) ≤ 1 + u := by linarith
  have hv : 0 < 1 - u := by linarith
  have hSs : 0 ≤ ss.sum := List.sum_nonneg hs
  have hSt : 0 ≤ t.sum := STree.sum_nonneg ht
  have hB0 : 0 ≤ t.fl R := STree.fl_nonneg R hu1.le ht
  have hB : (1 - u) ^ n * t.sum ≤ t.fl R :=
    le_trans (mul_le_mul_of_nonneg_right (pow_le_pow_of_le_one hv.le (by linarith) hnodes) hSt)
      (STree.fl_ge R hu0 hu1.le ht)
  have hρe := rho_pow_nonneg hu0 hu1 e
  have hρn := rho_pow_nonneg hu0 hu1 n
  have hm0 : 0 ≤ m := by
    have : 0 < m * (1 - u) :=
      lt_of_lt_of_le (lt_of_lt_of_le zero_lt_one (one_le_pow₀ (one_le_rho hu0 hu1))) hm
    exact (pos_of_mul_pos_left this hv.le).le
  calc R.flSum ss ≤ (1 + u) ^ ss.length * ss.sum := R.flSum_le hu0 hu1.le hs
    _ ≤ (1 + u) ^ n * ss.sum := mul_le_mul_of_nonneg_right (pow_le_pow_right₀ h1u hlen) hSs
    _ ≤ (1 + u) ^ n * (rho u ^ e * t.sum) :=
        mul_le_mul_of_nonneg_left hdom (pow_nonneg (by linarith) n)
    _ = rho u ^ e * rho u ^ n * ((1 - u) ^ n * t.sum) := by
        rw [← rho_mul hu1, mul_pow]; ring
    _ ≤ rho u ^ e * rho u ^ n * t.fl R := mul_le_mul_of_nonneg_left hB (mul_nonneg hρe hρn)
    _ = rho u ^ (n + e) * t.fl R := by ring
    _ ≤ m * (1 - u) * t.fl R := mul_le_mul_of_nonneg_right hm hB0
    _ = (1 - u) * (t.fl R * m) := by ring
    _ ≤ R.r (t.fl R * m) := R.le_r (mul_nonneg hB0 hm0)

/-! ### f64: u = 2⁻⁵³, m = 1 + 2⁻⁴⁰ -/

/-- f64 의 단위 반올림 u = 2⁻⁵³ -/
def u64 : ℝ := 1 / 2 ^ 53

/-- 여유 m = 1 + 2⁻⁴⁰. f64 로 정확히 나타난다(`bounds::MARGIN`). -/
def margin : ℝ := 1 + 1 / 2 ^ 40

/-- ρ^N·(1 − u)^(2N) = (1 − u²)^N ≤ 1. -/
theorem rho_pow_mul_le_one {u : ℝ} (hu0 : 0 ≤ u) (hu1 : u < 1) (N : ℕ) :
    rho u ^ N * (1 - u) ^ (2 * N) ≤ 1 := by
  rw [pow_mul, ← mul_pow]
  have h : rho u * (1 - u) ^ 2 = (1 + u) * (1 - u) := by
    rw [sq, ← mul_assoc, rho_mul hu1]
  rw [h]
  exact pow_le_one₀ (mul_nonneg (by linarith) (by linarith)) (by nlinarith)

/-- ρ^N ≤ 1/(1 − 2N·u) (1 − 2N·u > 0): `rho_pow_mul_le_one` 과 Bernoulli `1 − 2N·u ≤ (1 − u)^(2N)`. -/
theorem rho_pow_mul_le {u : ℝ} (hu0 : 0 ≤ u) (hu1 : u < 1) (N : ℕ) :
    rho u ^ N * (1 - 2 * N * u) ≤ 1 := by
  have hb : 1 - 2 * N * u ≤ (1 - u) ^ (2 * N) := by
    have := one_add_mul_le_pow (a := -u) (by linarith) (2 * N)
    have e1 : (1 : ℝ) + -u = 1 - u := by ring
    rw [e1] at this
    push_cast at this
    linarith
  calc rho u ^ N * (1 - 2 * N * u) ≤ rho u ^ N * (1 - u) ^ (2 * N) :=
        mul_le_mul_of_nonneg_left hb (rho_pow_nonneg hu0 hu1 N)
    _ ≤ 1 := rho_pow_mul_le_one hu0 hu1 N

/-- 덧셈·반올림이 모두 N ≤ 1040 번이면 여유 m·(1 − u) 가 ρ^N 을 덮는다. -/
theorem rho_pow_le_margin {N : ℕ} (hN : N ≤ 1040) : rho u64 ^ N ≤ margin * (1 - u64) := by
  have hu0 : (0 : ℝ) ≤ u64 := by norm_num [u64]
  have hu1 : u64 < 1 := by norm_num [u64]
  have h1 : rho u64 ^ N ≤ rho u64 ^ 1040 := pow_le_pow_right₀ (one_le_rho hu0 hu1) hN
  have hc : (0 : ℝ) < 1 - 2 * ((1040 : ℕ) : ℝ) * u64 := by norm_num [u64]
  have key : rho u64 ^ 1040 * (1 - 2 * ((1040 : ℕ) : ℝ) * u64)
      ≤ margin * (1 - u64) * (1 - 2 * ((1040 : ℕ) : ℝ) * u64) :=
    le_trans (rho_pow_mul_le hu0 hu1 1040) (by norm_num [margin, u64])
  exact h1.trans (le_of_mul_le_mul_right key hc)

/-- 여유 2⁻⁴⁰ 의 충분성: 질의 단어 n ≤ 1024(`bounds::MAX_PRUNE_TERMS`), 단어 몫의 ρ 지수 e ≤ 16 이면
`((1 + 2⁻⁵³)/(1 − 2⁻⁵³))^(n + e) ≤ (1 + 2⁻⁴⁰)·(1 − 2⁻⁵³)`. e 는 BM25 4, BM25+ 5 다. -/
theorem margin_suffices {n e : ℕ} (hn : n ≤ 1024) (he : e ≤ 16) :
    rho u64 ^ (n + e) ≤ margin * (1 - u64) :=
  rho_pow_le_margin (by omega)

/-- 문서 점수 ≤ 여유 상한(f64). 최종 점수(질의 순서, 0.0 부터 더한 f64)는 아무 나무 꼴로 더한 상한 합 B 에
`1 + 2⁻⁴⁰` 를 곱해 반올림한 값(`bounds::upper(B)`) 이하다. 그래서 `ub(d) := upper(B)` 가 `prune_daat`·
`prune_strict` 의 가정 `hub : ∀ x, s x ≤ ub x` 를 채운다.

셈: n 은 최종 점수의 덧셈 수(문서에 있는 단어 수, 0.0 + x 포함)와 상한 나무의 덧셈 수(잎 수 − 1, 0.0 잎 포함)
둘 다의 상한이고, e 는 단어별 지배의 ρ 지수다. 질의 단어 ≤ 1024(`MAX_PRUNE_TERMS`)이고 상한 나무의 잎이 단어마다
하나와 0.0 시작 하나 이하면 n ≤ 1024 다. BM25+ 는 e = 5 라 0.0 시작을 열한 개 더 넣어도 n + e ≤ 1040 이다. -/
theorem score_le_upper_f64 (R : Rnd u64) {ss : List ℝ} {t : STree} {n e : ℕ}
    (hs : ∀ x ∈ ss, 0 ≤ x) (ht : ∀ x ∈ t.leaves, 0 ≤ x) (hlen : ss.length ≤ n)
    (hnodes : t.nodes ≤ n) (hne : n + e ≤ 1040)
    (hdom : ss.sum ≤ rho u64 ^ e * t.sum) : R.flSum ss ≤ R.r (t.fl R * margin) :=
  score_le_upper R (by norm_num [u64]) (by norm_num [u64]) hs ht hlen hnodes hdom
    (rho_pow_le_margin hne)

/-- 모형은 비어 있지 않다: 반올림하지 않는 `r = id` 도 `Rnd u`(0 ≤ u)다. 그래서 위 정리의 가정이 모순이라
아무것이나 나오는 경우가 아니다. -/
def Rnd.exact {u : ℝ} (hu : 0 ≤ u) : Rnd u where
  r := id
  mono := monotone_id
  rel := fun x hx => by simpa using mul_nonneg hu hx

end Hapax
