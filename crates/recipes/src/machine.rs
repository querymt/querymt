//! What the machine has, and whether a recipe fits it.
//!
//! Facts are read by the host (design D8): RAM through `sysinfo`, GPU memory through
//! `nvidia-smi`, and unified memory on Apple silicon. Anything that cannot be read is `None`,
//! which makes the fit `unknown`, never an error.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::document::Requires;

/// A machine figure this far below a requirement still meets it (nominal sizes are rounded).
const TOLERANCE: f64 = 0.95;
const NVIDIA_SMI_LIMIT: Duration = Duration::from_secs(2);
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// The parts of the machine that matter for a recipe.
#[derive(Debug, Clone, PartialEq)]
pub struct MachineFacts {
    /// Total system memory, in GB. `None` when it cannot be read.
    pub ram_gb: Option<f64>,
    /// Memory of each GPU, in GB. `None` when it cannot be read. Ignored when `unified`.
    pub gpus_gb: Option<Vec<f64>>,
    /// The GPU shares the system memory (Apple silicon): the machine counts as one GPU.
    pub unified: bool,
}

/// Whether a recipe fits a machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fit {
    Yes,
    /// Does not fit, with the reason.
    No(String),
    Unknown,
}

impl Fit {
    pub fn as_str(&self) -> &'static str {
        match self {
            Fit::Yes => "yes",
            Fit::No(_) => "no",
            Fit::Unknown => "unknown",
        }
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Fit::No(reason) => Some(reason),
            _ => None,
        }
    }

    /// Sort rank: fit `yes` before `unknown` before `no`.
    pub fn rank(&self) -> u8 {
        match self {
            Fit::Yes => 0,
            Fit::Unknown => 1,
            Fit::No(_) => 2,
        }
    }
}

fn gb(value: f64) -> String {
    if (value - value.round()).abs() < 0.05 {
        format!("{} GB", value.round() as u64)
    } else {
        format!("{value:.1} GB")
    }
}

fn meets(figure: f64, need: f64) -> bool {
    figure >= need * TOLERANCE
}

/// Whether a machine with `facts` can run something that needs `requires`.
pub fn fit(requires: Option<&Requires>, facts: &MachineFacts) -> Fit {
    let Some(requires) = requires else {
        return Fit::Unknown;
    };
    if requires.vram_gb.is_none() && requires.ram_gb.is_none() {
        return Fit::Unknown;
    }
    if facts.unified {
        return fit_unified(requires, facts);
    }
    let mut unknown = false;

    if let Some(need) = requires.ram_gb {
        match facts.ram_gb {
            Some(have) if !meets(have, need) => {
                return Fit::No(format!(
                    "Needs {} of system memory; this machine has {}",
                    gb(need),
                    gb(have)
                ));
            }
            Some(_) => {}
            None => unknown = true,
        }
    }
    if let Some(need) = requires.vram_gb {
        match &facts.gpus_gb {
            None => unknown = true,
            Some(cards) => {
                let enough = cards.iter().filter(|c| meets(**c, need)).count();
                if enough < requires.gpus as usize {
                    let largest = cards
                        .iter()
                        .copied()
                        .fold(None, |m: Option<f64>, c| Some(m.map_or(c, |m| m.max(c))));
                    let reason = if requires.gpus == 1 {
                        match largest {
                            Some(card) => format!(
                                "Needs a GPU with {} of memory; this machine has {}",
                                gb(need),
                                gb(card)
                            ),
                            None => format!(
                                "Needs a GPU with {} of memory; this machine has no GPU",
                                gb(need)
                            ),
                        }
                    } else if cards.len() < requires.gpus as usize {
                        format!(
                            "Needs {} GPUs with {} of memory each; this machine has {}",
                            requires.gpus,
                            gb(need),
                            cards.len()
                        )
                    } else {
                        format!(
                            "Needs {} GPUs with {} of memory each; only {} of this machine's {} have that much",
                            requires.gpus,
                            gb(need),
                            enough,
                            cards.len()
                        )
                    };
                    return Fit::No(reason);
                }
            }
        }
    }
    if unknown { Fit::Unknown } else { Fit::Yes }
}

fn fit_unified(requires: &Requires, facts: &MachineFacts) -> Fit {
    if requires.gpus > 1 && requires.vram_gb.is_some() {
        return Fit::No(format!(
            "Needs {} GPUs with {} of memory each; this machine has 1",
            requires.gpus,
            gb(requires.vram_gb.unwrap_or(0.0))
        ));
    }
    let Some(have) = facts.ram_gb else {
        return Fit::Unknown;
    };
    let need =
        f64::from(requires.gpus) * requires.vram_gb.unwrap_or(0.0) + requires.ram_gb.unwrap_or(0.0);
    if meets(have, need) {
        Fit::Yes
    } else {
        Fit::No(format!(
            "Needs {} of memory, which the GPU shares with the system; this machine has {}",
            gb(need),
            gb(have)
        ))
    }
}

/// Memory of each GPU, in GB, from the output of
/// `nvidia-smi --query-gpu=memory.total --format=csv,noheader,nounits` (one MiB figure per line).
pub fn parse_nvidia_smi(output: &str) -> Option<Vec<f64>> {
    let mut cards = Vec::new();
    for line in output.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let mib: f64 = line.split_whitespace().next()?.parse().ok()?;
        if !mib.is_finite() || mib <= 0.0 {
            return None;
        }
        cards.push(mib / 1024.0);
    }
    (!cards.is_empty()).then_some(cards)
}

fn read_nvidia_smi() -> Option<Vec<f64>> {
    use std::io::Read;
    use std::process::{Command, Stdio};

    let mut child = Command::new("nvidia-smi")
        .args(["--query-gpu=memory.total", "--format=csv,noheader,nounits"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait().ok()? {
            Some(status) if status.success() => break,
            Some(_) => return None,
            None if started.elapsed() > NVIDIA_SMI_LIMIT => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    let mut output = String::new();
    child.stdout.take()?.read_to_string(&mut output).ok()?;
    parse_nvidia_smi(&output)
}

fn read_ram_gb() -> Option<f64> {
    let mut system = sysinfo::System::new();
    system.refresh_memory();
    let total = system.total_memory();
    (total > 0).then_some(total as f64 / GIB)
}

/// Free space, in bytes, on the volume that holds `path` (or its nearest existing parent).
/// `None` when it cannot be read; callers then skip the check.
pub fn free_disk_bytes(path: &std::path::Path) -> Option<u64> {
    let mut probe = Some(path);
    while let Some(candidate) = probe {
        if candidate.exists() {
            return fs2::available_space(candidate).ok();
        }
        probe = candidate.parent();
    }
    None
}

impl MachineFacts {
    /// Read this machine. Done once per process; later calls return the first reading.
    pub fn detect() -> MachineFacts {
        static FACTS: OnceLock<MachineFacts> = OnceLock::new();
        FACTS
            .get_or_init(|| {
                let unified = cfg!(all(target_os = "macos", target_arch = "aarch64"));
                MachineFacts {
                    ram_gb: read_ram_gb(),
                    gpus_gb: if unified { None } else { read_nvidia_smi() },
                    unified,
                }
            })
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pc(ram: Option<f64>, gpus: Option<Vec<f64>>) -> MachineFacts {
        MachineFacts {
            ram_gb: ram,
            gpus_gb: gpus,
            unified: false,
        }
    }

    fn mac(ram: f64) -> MachineFacts {
        MachineFacts {
            ram_gb: Some(ram),
            gpus_gb: None,
            unified: true,
        }
    }

    fn req(vram: Option<f64>, gpus: u32, ram: Option<f64>) -> Requires {
        Requires {
            vram_gb: vram,
            gpus,
            ram_gb: ram,
        }
    }

    #[test]
    fn free_disk_bytes_reads_an_existing_folder() {
        let dir = tempfile::tempdir().unwrap();
        assert!(free_disk_bytes(&dir.path().join("not/yet/there")).is_some_and(|b| b > 0));
    }

    #[test]
    fn card_too_small() {
        let fit = fit(Some(&req(Some(24.0), 1, None)), &pc(None, Some(vec![16.0])));
        assert_eq!(
            fit,
            Fit::No("Needs a GPU with 24 GB of memory; this machine has 16 GB".into())
        );
    }

    #[test]
    fn not_enough_cards() {
        let fit = fit(Some(&req(Some(24.0), 2, None)), &pc(None, Some(vec![24.0])));
        let reason = fit.reason().unwrap().to_string();
        assert!(
            reason.contains("2 GPUs") && reason.contains("has 1"),
            "{reason}"
        );
    }

    #[test]
    fn nominal_size_meets_the_requirement() {
        let fit = fit(Some(&req(None, 1, Some(32.0))), &pc(Some(31.3), None));
        assert_eq!(fit, Fit::Yes);
    }

    #[test]
    fn gpu_memory_cannot_be_read() {
        let fit = fit(Some(&req(Some(24.0), 1, None)), &pc(Some(64.0), None));
        assert_eq!(fit, Fit::Unknown);
    }

    #[test]
    fn recipe_without_requirements() {
        assert_eq!(fit(None, &pc(Some(64.0), Some(vec![24.0]))), Fit::Unknown);
    }

    #[test]
    fn mac_with_enough_memory() {
        let fit = fit(Some(&req(Some(24.0), 1, Some(30.0))), &mac(64.0));
        assert_eq!(fit, Fit::Yes);
    }

    #[test]
    fn mac_with_too_little_memory() {
        let fit = fit(Some(&req(Some(24.0), 1, None)), &mac(16.0));
        let reason = fit.reason().unwrap().to_string();
        assert!(
            reason.contains("24 GB") && reason.contains("16 GB"),
            "{reason}"
        );
    }

    #[test]
    fn two_card_recipe_on_a_mac() {
        let fit = fit(Some(&req(Some(24.0), 2, None)), &mac(128.0));
        let reason = fit.reason().unwrap().to_string();
        assert!(
            reason.contains("2 GPUs") && reason.contains("has 1"),
            "{reason}"
        );
    }

    #[test]
    fn too_little_ram_is_no_even_when_gpu_memory_is_unknown() {
        let fit = fit(Some(&req(Some(24.0), 1, Some(64.0))), &pc(Some(16.0), None));
        assert!(matches!(fit, Fit::No(_)));
    }

    #[test]
    fn nvidia_smi_output_with_two_cards() {
        let cards = parse_nvidia_smi("24576\n24576\n").unwrap();
        assert_eq!(cards, vec![24.0, 24.0]);
    }

    #[test]
    fn nvidia_smi_output_with_one_card_and_noise() {
        assert_eq!(parse_nvidia_smi("  8192 \n\n").unwrap(), vec![8.0]);
        assert!(parse_nvidia_smi("NVIDIA-SMI has failed").is_none());
        assert!(parse_nvidia_smi("").is_none());
    }
}
