//! hapax-eval — 검색 평가기.
//!
//! TREC 형식 정답(qrels)과 실행 결과(run)를 읽어 질의별 지표를 내고,
//! 두 시스템을 질의 단위로 짝지어 비교한다(쌍대 bootstrap CI·부호 뒤집기 무작위화 검정·Holm 보정).
//! 판정자 사이의 일치도를 재고(`agree`), 두 판정자의 판정을 셋째 판정으로 합친다(`merge`). 합치기 전에 판정
//! 폴더끼리 판정 조건을 견준다(`judged`). run 상위에서 판정 없는 쌍을 고른다(`unjudged`).

pub mod agree;
pub mod compare;
pub mod judged;
pub mod merge;
pub mod metrics;
pub mod paired;
pub mod stats;
pub mod trec;
pub mod unjudged;

pub use agree::{Agreement, agreement};
pub use compare::{CompareConfig, Comparison, Report, Verdict, compare};
pub use metrics::{Evaluation, Metric};
pub use paired::{Paired, paired};
pub use trec::{Qrels, Run};
