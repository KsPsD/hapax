import Hapax

/-! 핵심 정리가 표준 공리(propext·Classical.choice·Quot.sound)만 쓰는지 본다. `sorryAx` 가 나오면 안 된다. -/

-- BM25 · BM25+
#print axioms Hapax.idf_nonneg
#print axioms Hapax.idf_pos
#print axioms Hapax.sat_strictMono
#print axioms Hapax.sat_lt_bound
#print axioms Hapax.sat_subadd
#print axioms Hapax.q_eq_sat
#print axioms Hapax.lb2_bm25_iff
#print axioms Hapax.lb2_premise_nonvacuous
#print axioms Hapax.lb2_bm25plus
#print axioms Hapax.lb2_threshold_1_2_0_75
#print axioms Hapax.lb2_threshold_0_9_0_4
-- L1 과 따름
#print axioms Hapax.sat_incr_le
#print axioms Hapax.sat_incr_eq
#print axioms Hapax.bm25plus_bound_le_uniform
#print axioms Hapax.delta_one_suffices
#print axioms Hapax.q_succ_sub_le
#print axioms Hapax.lb2_bm25plus_uniform
#print axioms Hapax.lb2_bm25_worst_iff
#print axioms Hapax.lb2_worst_values
#print axioms Hapax.lb2_worst_feasible
#print axioms Hapax.uniform_delta_values
#print axioms Hapax.lb2_bm25fplus_same_field
-- BM25F · L2
#print axioms Hapax.bm25f_field_floor
#print axioms Hapax.bm25fPlus_field_floor
-- 순위 · 가지치기
#print axioms Hapax.dcg_le_ideal
#print axioms Hapax.ndcg_le_one
#print axioms Hapax.prune_strict
#print axioms Hapax.prune_daat
#print axioms Hapax.prune_nonstrict_unsafe
-- f64 반올림 · 가지치기 상한
#print axioms Hapax.STree.fl_le
#print axioms Hapax.STree.fl_ge
#print axioms Hapax.STree.length_leaves
#print axioms Hapax.Rnd.flSum_le
#print axioms Hapax.Rnd.flSum_ge
#print axioms Hapax.q_corner_le
#print axioms Hapax.Rnd.flTerm_le_corner
#print axioms Hapax.Rnd.flTermPlus_le_corner
#print axioms Hapax.Rnd.flNorm_mono
#print axioms Hapax.sum_dom
#print axioms Hapax.score_le_upper
#print axioms Hapax.rho_pow_le_margin
#print axioms Hapax.margin_suffices
#print axioms Hapax.score_le_upper_f64
#print axioms Hapax.Rnd.exact
