//! How much of the machine Kaleido itself is using, sampled once a second while somebody looks.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

/// Samples kept for the graphs: two minutes at one a second.
pub const HISTORY: usize = 120;

/// How often a sample is taken. Reading CPU use needs two readings at least this far apart.
pub const INTERVAL: Duration = Duration::from_secs(1);

pub struct Usage {
    live: Option<Live>,
    /// Resident memory in bytes, oldest first.
    pub memory: VecDeque<u64>,
    /// CPU use in percent of one core, oldest first.
    pub cpu: VecDeque<f32>,
    /// Memory of the whole machine, in bytes.
    pub total_memory: u64,
    /// How long the process has been running.
    pub uptime: Duration,
    /// Logical cores, which is the most a CPU reading can reach in units of 100 %.
    pub cores: usize,
}

struct Live {
    sys: System,
    pid: Pid,
    last: Instant,
}

impl Usage {
    pub fn new() -> Self {
        let mut usage = Self::empty();
        if let (Ok(pid), Ok(sys)) = (sysinfo::get_current_pid(), System::new()) {
            usage.live = Some(Live {
                sys,
                pid,
                // Due straight away: the first reading only primes the CPU counter.
                last: Instant::now() - INTERVAL,
            });
            usage.cores = std::thread::available_parallelism().map_or(1, |n| n.get());
            usage.sample();
        }
        usage
    }

    /// Fixed figures that never change, so screenshots and tests come out the same every time.
    pub fn demo() -> Self {
        let mut usage = Self::empty();
        usage.total_memory = 16 << 30;
        usage.cores = 8;
        usage.uptime = Duration::from_secs(47 * 60 + 12);
        for i in 0..HISTORY {
            let wave = ((i as f32) / 9.0).sin() * 0.5 + 0.5;
            usage
                .memory
                .push_back(((142.0 + 38.0 * wave + i as f32 * 0.2) * 1_048_576.0) as u64);
            usage.cpu.push_back(1.5 + 5.0 * wave);
        }
        usage
    }

    fn empty() -> Self {
        Self {
            live: None,
            memory: VecDeque::new(),
            cpu: VecDeque::new(),
            total_memory: 0,
            uptime: Duration::ZERO,
            cores: 1,
        }
    }

    /// True while the figures come from the running process rather than fixed demo values.
    pub fn is_live(&self) -> bool {
        self.live.is_some()
    }

    /// Takes a sample if one is due. Returns whether the figures changed.
    pub fn tick(&mut self) -> bool {
        match &self.live {
            Some(live) if live.last.elapsed() >= INTERVAL => {
                self.sample();
                true
            }
            _ => false,
        }
    }

    fn sample(&mut self) {
        let Some(live) = &mut self.live else { return };
        live.last = Instant::now();
        live.sys.refresh_memory();
        live.sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[live.pid]),
            true,
            ProcessRefreshKind::nothing().with_cpu().with_memory(),
        );
        self.total_memory = live.sys.total_memory();
        let Some(process) = live.sys.process(live.pid) else {
            return;
        };
        push(&mut self.memory, process.memory());
        push(&mut self.cpu, process.cpu_usage());
        self.uptime = Duration::from_secs(process.run_time());
    }

    pub fn memory_now(&self) -> u64 {
        self.memory.back().copied().unwrap_or(0)
    }

    pub fn cpu_now(&self) -> f32 {
        self.cpu.back().copied().unwrap_or(0.0)
    }
}

impl Default for Usage {
    fn default() -> Self {
        Self::new()
    }
}

fn push<T>(history: &mut VecDeque<T>, value: T) {
    if history.len() == HISTORY {
        history.pop_front();
    }
    history.push_back(value);
}

/// Bytes as "182 MB" or "1.4 GB".
pub fn bytes(n: u64) -> String {
    const MB: f64 = 1_048_576.0;
    let mb = n as f64 / MB;
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else {
        format!("{mb:.0} MB")
    }
}

/// A duration as "47 min", "3 h 05 min" or "2 d 4 h".
pub fn span(d: Duration) -> String {
    let s = d.as_secs();
    let (days, hours, mins) = (s / 86_400, s % 86_400 / 3600, s % 3600 / 60);
    if days > 0 {
        format!("{days} d {hours} h")
    } else if hours > 0 {
        format!("{hours} h {mins:02} min")
    } else if mins > 0 {
        format!("{mins} min")
    } else {
        format!("{s} s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_switch_to_gigabytes() {
        assert_eq!(bytes(182 << 20), "182 MB");
        assert_eq!(bytes(1536 << 20), "1.5 GB");
    }

    #[test]
    fn spans_read_naturally() {
        assert_eq!(span(Duration::from_secs(9)), "9 s");
        assert_eq!(span(Duration::from_secs(47 * 60 + 12)), "47 min");
        assert_eq!(span(Duration::from_secs(3 * 3600 + 5 * 60)), "3 h 05 min");
        assert_eq!(span(Duration::from_secs(2 * 86_400 + 4 * 3600)), "2 d 4 h");
    }

    #[test]
    fn history_is_capped() {
        let mut h = VecDeque::new();
        for i in 0..HISTORY + 10 {
            push(&mut h, i);
        }
        assert_eq!(h.len(), HISTORY);
        assert_eq!(h.front(), Some(&10));
    }

    #[test]
    fn demo_figures_are_fixed() {
        let u = Usage::demo();
        assert!(!u.is_live());
        assert_eq!(u.memory.len(), HISTORY);
        assert!(u.memory_now() > 0);
    }
}
