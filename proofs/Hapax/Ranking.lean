import Mathlib

/-!
# 순위 지표와 가지치기

1. nDCG ≤ 1: 이득을 내림차순으로 놓은 순서가 어떤 배치보다 DCG 가 크거나 같다.
2. 가지치기(MaxScore·WAND 류) 안전 조건. 순서 규칙은 엔진과 같다: 점수 내림차순, 동점은 docid 오름차순.
   - 엄격한 비교(`ub < θ`)로 자르면 안전하다.
   - docid 오름차순으로 도는 경우(DAAT)에는 `ub ≤ θ` 로 잘라도 안전하다.
   - 순서 보장 없이 `≤` 로 자르면 안전하지 않다(반례).

엔진은 아직 가지치기 없이 전수 채점한다. 2는 가지치기를 넣을 때 비교 연산을 고르는 근거다.
-/

noncomputable section

namespace Hapax

open Finset

/-! ## 1. DCG -/

/-- 이득 g 를 내림차순으로 놓은 순서가 어떤 배치 σ 보다 DCG 가 크거나 같다(재배열 부등식).
할인 d 는 순위가 내려갈수록 작다(`1/log₂(i+2)` 등). -/
theorem dcg_le_ideal {n : ℕ} (g d : Fin n → ℝ) (hg : Antitone g) (hd : Antitone d)
    (σ : Equiv.Perm (Fin n)) :
    ∑ i, g i * d (σ i) ≤ ∑ i, g i * d i :=
  (hg.monovary hd).sum_mul_comp_perm_le_sum_mul

/-- nDCG ≤ 1. 이상적 DCG 가 양수일 때. -/
theorem ndcg_le_one {n : ℕ} (g d : Fin n → ℝ) (hg : Antitone g) (hd : Antitone d)
    (σ : Equiv.Perm (Fin n)) (hI : 0 < ∑ i, g i * d i) :
    (∑ i, g i * d (σ i)) / (∑ i, g i * d i) ≤ 1 :=
  (div_le_one₀ hI).mpr (dcg_le_ideal g d hg hd σ)

/-! ## 2. 가지치기 안전 조건 -/

section Prune

variable {D α : Type*} [Fintype D] [LinearOrder D] [LinearOrder α]

/-- a 가 d 보다 앞선다: 점수가 크거나, 같으면 docid 가 작다. -/
def Beats (s : D → α) (a d : D) : Prop := s d < s a ∨ (s a = s d ∧ a < d)

instance (s : D → α) (a d : D) : Decidable (Beats s a d) := by
  unfold Beats; infer_instance

/-- d 가 상위 k 안에 든다: d 보다 앞서는 문서가 k 개 미만이다. -/
def InTopK (s : D → α) (k : ℕ) (d : D) : Prop := (univ.filter (fun a => Beats s a d)).card < k

/-- 엄격한 비교로 자르면 안전하다. ub 는 점수 상한, S 는 이미 본 k 개 이상의 문서, θ 는 S 의 최저 점수
이하의 값이다. `ub d < θ` 이면 d 는 상위 k 가 아니다. -/
theorem prune_strict (s ub : D → α) (hub : ∀ x, s x ≤ ub x) (k : ℕ) (S : Finset D) (θ : α)
    (hS : k ≤ S.card) (hθ : ∀ a ∈ S, θ ≤ s a) (d : D) (hd : ub d < θ) : ¬ InTopK s k d := by
  unfold InTopK
  push Not
  calc k ≤ S.card := hS
    _ ≤ (univ.filter (fun a => Beats s a d)).card := by
      apply card_le_card
      intro a ha
      simp only [mem_filter, mem_univ, true_and]
      exact Or.inl (lt_of_le_of_lt (hub d) (lt_of_lt_of_le hd (hθ a ha)))

/-- 이미 본 문서가 모두 d 보다 docid 가 작으면(docid 오름차순 순회) `ub d ≤ θ` 로 잘라도 안전하다.
동점이면 먼저 본 문서가 앞서기 때문이다. -/
theorem prune_daat (s ub : D → α) (hub : ∀ x, s x ≤ ub x) (k : ℕ) (S : Finset D) (θ : α)
    (hS : k ≤ S.card) (hθ : ∀ a ∈ S, θ ≤ s a) (d : D) (hbefore : ∀ a ∈ S, a < d)
    (hd : ub d ≤ θ) : ¬ InTopK s k d := by
  unfold InTopK
  push Not
  calc k ≤ S.card := hS
    _ ≤ (univ.filter (fun a => Beats s a d)).card := by
      apply card_le_card
      intro a ha
      simp only [mem_filter, mem_univ, true_and]
      have h1 : s d ≤ s a := le_trans (hub d) (le_trans hd (hθ a ha))
      rcases lt_or_eq_of_le h1 with h | h
      · exact Or.inl h
      · exact Or.inr ⟨h.symm, hbefore a ha⟩

end Prune

/-- 반례: 이미 본 문서(docid 1)보다 docid 가 작은 d(docid 0)가 동점이면, `ub d ≤ θ` 로 잘랐을 때
상위 1 에 들어야 할 d 를 빠뜨린다. -/
theorem prune_nonstrict_unsafe :
    ∃ (s ub : Fin 2 → ℕ) (S : Finset (Fin 2)) (θ : ℕ) (d : Fin 2),
      (∀ x, s x ≤ ub x) ∧ 1 ≤ S.card ∧ (∀ a ∈ S, θ ≤ s a) ∧ ub d ≤ θ ∧ InTopK s 1 d := by
  refine ⟨fun _ => 1, fun _ => 1, {1}, 1, 0, ?_, ?_, ?_, ?_, ?_⟩
  · intro x; exact le_refl _
  · simp
  · intro a _; exact le_refl _
  · exact le_refl _
  · unfold InTopK; decide

end Hapax
