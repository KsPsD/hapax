//! 단계별 시간. `--timings` 로 stderr 에 한 줄 JSON 으로 낸다(측정용).

use std::time::Instant;

use serde::Serialize;

#[derive(Debug, Clone)]
pub struct Timings {
    start: Instant,
    last: Instant,
    stages: Vec<(&'static str, f64)>,
}

impl Default for Timings {
    fn default() -> Self {
        Self::new()
    }
}

impl Timings {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            start: now,
            last: now,
            stages: Vec::new(),
        }
    }

    /// 마지막 표시부터 지금까지를 `stage` 에 더한다.
    pub fn mark(&mut self, stage: &'static str) {
        let now = Instant::now();
        let ms = now.duration_since(self.last).as_secs_f64() * 1e3;
        self.last = now;
        match self.stages.iter_mut().find(|(name, _)| *name == stage) {
            Some((_, total)) => *total += ms,
            None => self.stages.push((stage, ms)),
        }
    }

    /// 시작부터 지금까지(ms).
    pub fn elapsed_ms(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 1e3
    }

    pub fn report(&self) -> TimingReport {
        TimingReport {
            total_ms: self.elapsed_ms(),
            stages: self
                .stages
                .iter()
                .map(|(name, ms)| Stage { name, ms: *ms })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Stage {
    pub name: &'static str,
    pub ms: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TimingReport {
    pub total_ms: f64,
    pub stages: Vec<Stage>,
}
