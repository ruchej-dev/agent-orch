//! Samples how much CPU and memory one stream's agent process tree uses.
//!
//! On Linux this reads `/proc/<pid>/stat` (CPU ticks and parent id) and
//! `/proc/<pid>/status` (resident memory) for the agent process and all its descendants. On a
//! platform without `/proc` the sampler returns `None` and the console simply shows no resource
//! line instead of failing the stream.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::time::Instant;

use orch_core::ResourceUsage;

const PROC_ROOT: &str = "/proc";
/// Linux user-space clock ticks per second (`USER_HZ` is 100 on every mainstream Linux build).
const LINUX_CLOCK_TICKS_PER_SECOND: f64 = 100.0;
const MAX_TREE_PROCESSES: usize = 256;
const MIN_SAMPLE_SECONDS: f64 = 0.05;

/// Remembers the previous CPU sample of one stream so the next sample can report a percentage.
#[derive(Clone, Debug, Default)]
pub(crate) struct ResourceSampler {
    pid: Option<u32>,
    last_ticks: Option<u64>,
    last_at: Option<Instant>,
    last: Option<ResourceUsage>,
}

impl ResourceSampler {
    pub(crate) fn sample(&mut self, pid: Option<u32>, now: Instant) -> Option<ResourceUsage> {
        let pid = pid?;
        let (ticks, memory_bytes) = sample_tree(Path::new(PROC_ROOT), pid)?;
        if self.pid != Some(pid) {
            *self = Self { pid: Some(pid), ..Self::default() };
        }
        let mut refresh_baseline = true;
        let cpu_tenths = match (self.last_ticks, self.last_at, self.last) {
            (Some(previous_ticks), Some(previous_at), Some(previous)) if ticks >= previous_ticks => {
                let elapsed = now.saturating_duration_since(previous_at).as_secs_f64();
                if elapsed >= MIN_SAMPLE_SECONDS {
                    let cpu_seconds = (ticks.saturating_sub(previous_ticks)) as f64 / LINUX_CLOCK_TICKS_PER_SECOND;
                    let percent = cpu_seconds / elapsed * 100.0;
                    Some((percent * 10.0).round().clamp(0.0, f64::from(u32::MAX)) as u32)
                } else {
                    refresh_baseline = false;
                    previous.cpu_tenths
                }
            }
            _ => self.last.and_then(|previous| previous.cpu_tenths),
        };
        let usage = ResourceUsage { memory_bytes, cpu_tenths };
        if refresh_baseline {
            self.last_ticks = Some(ticks);
            self.last_at = Some(now);
        }
        self.last = Some(usage);
        Some(usage)
    }
}

fn sample_tree(proc_root: &Path, root_pid: u32) -> Option<(u64, u64)> {
    let entries = std::fs::read_dir(proc_root).ok()?;
    let mut processes: HashMap<u32, (u32, u64)> = HashMap::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(pid) = file_name.to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        if let Some((ppid, ticks)) = read_stat(proc_root, pid) {
            processes.insert(pid, (ppid, ticks));
        }
    }
    if !processes.contains_key(&root_pid) {
        return None;
    }
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (pid, (ppid, _)) in &processes {
        if processes.contains_key(ppid) {
            children.entry(*ppid).or_default().push(*pid);
        }
    }
    let mut visited: HashSet<u32> = HashSet::new();
    let mut queue: VecDeque<u32> = VecDeque::new();
    queue.push_back(root_pid);
    let mut ticks = 0u64;
    let mut memory_bytes = 0u64;
    while let Some(pid) = queue.pop_front() {
        if visited.len() >= MAX_TREE_PROCESSES {
            break;
        }
        if !visited.insert(pid) {
            continue;
        }
        if let Some((_, process_ticks)) = processes.get(&pid) {
            ticks = ticks.saturating_add(*process_ticks);
        }
        memory_bytes = memory_bytes.saturating_add(read_rss_bytes(proc_root, pid));
        if let Some(kids) = children.get(&pid) {
            for kid in kids {
                if !visited.contains(kid) {
                    queue.push_back(*kid);
                }
            }
        }
    }
    Some((ticks, memory_bytes))
}

fn read_stat(proc_root: &Path, pid: u32) -> Option<(u32, u64)> {
    let text = std::fs::read_to_string(proc_root.join(pid.to_string()).join("stat")).ok()?;
    let close = text.rfind(')')?;
    let rest = text.get(close.saturating_add(1)..)?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let ppid = fields.get(1)?.parse::<u32>().ok()?;
    let utime = fields.get(11)?.parse::<u64>().ok()?;
    let stime = fields.get(12)?.parse::<u64>().ok()?;
    Some((ppid, utime.saturating_add(stime)))
}

fn read_rss_bytes(proc_root: &Path, pid: u32) -> u64 {
    let Ok(text) = std::fs::read_to_string(proc_root.join(pid.to_string()).join("status")) else {
        return 0;
    };
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let mut parts = rest.split_whitespace();
            let number = parts.next().and_then(|value| value.parse::<u64>().ok()).unwrap_or(0);
            let multiplier = match parts.next() {
                Some("B") => 1u64,
                _ => 1024u64,
            };
            return number.saturating_mul(multiplier);
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn samples_the_current_process_tree_memory_and_cpu() {
        let pid = std::process::id();
        let mut sampler = ResourceSampler::default();
        let start = Instant::now();
        let first = sampler.sample(Some(pid), start).expect("/proc is readable on Linux");
        assert!(first.memory_bytes > 0, "the sampler reads the process RSS: {first:?}");
        assert_eq!(first.cpu_tenths, None, "the first sample has no previous CPU ticks");
        let second = sampler.sample(Some(pid), start + Duration::from_secs(1)).expect("second sample");
        assert!(second.memory_bytes > 0);
        assert!(second.cpu_tenths.is_some(), "the second sample reports a CPU percentage");
        let mut sampler = ResourceSampler::default();
        assert_eq!(sampler.sample(Some(pid), start).and_then(|usage| usage.cpu_tenths), None);
        let early = sampler.sample(Some(pid), start + Duration::from_millis(20)).expect("early sample");
        assert_eq!(early.cpu_tenths, None, "a sample below the minimum interval keeps the baseline");
        let later = sampler.sample(Some(pid), start + Duration::from_millis(60)).expect("later sample");
        assert!(later.cpu_tenths.is_some(), "a later sample after the minimum interval reports CPU");
        assert_eq!(sampler.sample(None, start), None, "no pid means no resource sample");
        assert_eq!(sampler.sample(Some(u32::MAX), start), None, "a missing process has no sample");
    }

    #[test]
    fn a_missing_proc_root_is_not_an_error() {
        assert_eq!(sample_tree(Path::new("/nonexistent-orch-proc"), std::process::id()), None);
    }
}
