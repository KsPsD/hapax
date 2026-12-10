//! CLI 가 내놓는 arm: ws·m·m-mixed.
//!
//! core [`Arm`] 은 비교 팔(G·M-mixed)을 명령행 값에서 숨긴다. 그 숨김은 tantivy 기준선 명령(`hapax-bench`)을 위한
//! 것이라 그대로 두고, CLI 는 이 목록을 따로 둔다. 분석·색인·신선도·병합·snippet·비밀 줄 판정은 arm 과 무관한
//! 같은 길을 탄다. arm 은 [`Arm`] 으로 바꿔 [`hapax_core::analysis::Analyzer`] 에 넘길 뿐이다.

use hapax_core::analysis::Arm;

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum CliArm {
    /// 어절(tantivy `default` 와 같은 토큰 열).
    Ws,
    /// 형태소(lindera ko-dic, Nori 기본값, 분해 `discard`).
    M,
    /// 형태소 + 복합어·활용형 원형(Nori `mixed`). 원형을 첫 조각과 같은 위치에 함께 남긴다.
    MMixed,
}

impl CliArm {
    /// `hapax status` 가 보이는 순서.
    pub const ALL: [CliArm; 3] = [Self::Ws, Self::M, Self::MMixed];

    /// `search`·`index`·`mcp` 의 `--arm` 기본값. 노트 잠금셋(80질의)에서 ws 대비 승격한 후보 가운데 nDCG@10 Δ 가 가장
    /// 크고 팔 하나뿐이며, 가장 큰 말뭉치의 cold 1회 왕복 p95 가 1 s 아래였다(`results/w3-vault-lock.md`).
    pub const DEFAULT: CliArm = Self::MMixed;

    pub fn arm(self) -> Arm {
        match self {
            Self::Ws => Arm::Ws,
            Self::M => Arm::M,
            Self::MMixed => Arm::MMixed,
        }
    }

    /// 명령행 값과 같은 이름(`ws`·`m`·`m-mixed`). 캐시 파일 이름(`index-<이름>.idx`)에도 쓴다.
    pub fn name(self) -> &'static str {
        self.arm().name()
    }
}

#[cfg(test)]
mod tests {
    use clap::ValueEnum;

    use super::*;

    /// 명령행 값·core 이름·캐시 파일 이름이 모두 같은 글이다. G 는 내놓지 않는다.
    #[test]
    fn names_match_the_core_arms() {
        for arm in CliArm::ALL {
            let value = arm.to_possible_value().unwrap();
            assert_eq!(value.get_name(), arm.name());
            assert_eq!(Arm::from_name(arm.name()), Some(arm.arm()));
        }
        let names: Vec<_> = CliArm::value_variants().iter().map(|a| a.name()).collect();
        assert_eq!(names, ["ws", "m", "m-mixed"]);
        assert!(CliArm::from_str("g", false).is_err());
    }
}
