//! hapax-eval — 검색 평가기.
//!
//! TREC 형식 정답(qrels)과 실행 결과(run)를 읽어 질의별 지표를 내고,
//! 두 시스템을 질의 단위로 짝지어 비교한다(쌍대 bootstrap CI·부호 뒤집기 무작위화 검정·Holm 보정).

pub mod agree;
pub mod compare;
pub mod metrics;
pub mod paired;
pub mod stats;
pub mod trec;

pub use agree::{Agreement, agreement};
pub use compare::{CompareConfig, Comparison, Report, Verdict, compare};
pub use metrics::{Evaluation, Metric};
pub use paired::{Paired, paired};
pub use trec::{Qrels, Run};
