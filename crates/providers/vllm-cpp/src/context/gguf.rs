//! Tensor-directory accounting. The bindings validate the file and supply model
//! metadata; their aggregate tensor byte count cannot distinguish widened tensors.

use std::io::{self, BufReader, Read};
use std::path::Path;

// model_loader.cpp's kGgufArchArms and each arm's HfConfig builder. Only
// ordinary K/V layouts are eligible for the full-attention upper bound.
const ARCHITECTURES: &[(&str, &str, bool)] = &[
    ("deepseek4", "DeepseekV4ForCausalLM", false),
    ("muse-glimmer", "MuseGlimmerForCausalLM", true),
    ("qwen35", "Qwen3_5ForConditionalGeneration", false),
    ("qwen35moe", "Qwen3_5MoeForConditionalGeneration", false),
    ("qwen3next", "Qwen3_5MoeForConditionalGeneration", false),
    ("qwen3", "Qwen3ForCausalLM", true),
    ("qwen4exp", "Qwen4ExpForConditionalGeneration", false),
    ("glm5next", "Glm5NextForConditionalGeneration", false),
    ("glm-dsa", "GlmMoeDsaForCausalLM", false),
    ("laguna", "LagunaForCausalLM", true),
    ("kolibri1", "Kolibri1ForCausalLM", true),
    ("flint", "FlintForCausalLM", true),
    ("olala", "OlalaForCausalLM", false),
    ("hy_v4_flash", "HyV4FlashForCausalLM", false),
    (
        "inkling2_loop",
        "Inkling2LoopForConditionalGeneration",
        false,
    ),
];

pub(crate) fn architecture(prefix: &str) -> Option<(&'static str, bool)> {
    ARCHITECTURES
        .iter()
        .find_map(|&(key, registry, ordinary_kv)| {
            (key == prefix).then_some((registry, ordinary_kv))
        })
}

fn invalid() -> io::Error {
    io::Error::other("unknown or invalid GGUF tensor layout")
}

type Reader = BufReader<std::fs::File>;

fn read<const N: usize>(r: &mut Reader) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    r.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn u32(r: &mut Reader) -> io::Result<u32> {
    Ok(u32::from_le_bytes(read(r)?))
}
fn u64(r: &mut Reader) -> io::Result<u64> {
    Ok(u64::from_le_bytes(read(r)?))
}

fn skip(r: &mut Reader, len: u64) -> io::Result<()> {
    r.seek_relative(i64::try_from(len).map_err(|_| invalid())?)
}

fn scalar_bytes(kind: u32) -> Option<u64> {
    match kind {
        0 | 1 | 7 => Some(1),
        2 | 3 => Some(2),
        4..=6 => Some(4),
        10..=12 => Some(8),
        _ => None,
    }
}

fn skip_value(r: &mut Reader, kind: u32) -> io::Result<()> {
    match kind {
        8 => {
            let n = u64(r)?;
            skip(r, n)
        }
        9 => {
            let item = u32(r)?;
            let count = u64(r)?;
            if item == 8 {
                for _ in 0..count {
                    skip_value(r, 8)?;
                }
                Ok(())
            } else {
                skip(
                    r,
                    scalar_bytes(item)
                        .and_then(|n| n.checked_mul(count))
                        .ok_or_else(invalid)?,
                )
            }
        }
        _ => skip(r, scalar_bytes(kind).ok_or_else(invalid)?),
    }
}

fn keep_quant(device: &str) -> bool {
    let enabled = |name, default| {
        std::env::var_os(name).map_or(default, |v| {
            !matches!(v.as_encoded_bytes(), b"" | b"0" | b"off" | b"false")
        })
    };
    !enabled("VT_CPU_REF", false)
        && enabled(
            "VT_GGUF_KEEP_QUANT",
            matches!(device, "cpu" | "cuda" | "rocm" | "vulkan"),
        )
}

/// Count actual block payloads for retained tensors, BF16 for materialized
/// tensors, and a second tied Qwen3 head where the loader can own one.
pub(super) fn resident_bytes(
    path: &Path,
    prefix: &str,
    device: &str,
    expected: u64,
) -> io::Result<u64> {
    let mut r = BufReader::new(std::fs::File::open(path)?);
    if &read::<4>(&mut r)? != b"GGUF" || !matches!(u32(&mut r)?, 2 | 3) {
        return Err(invalid());
    }
    let count = u64(&mut r)?;
    let metadata = u64(&mut r)?;
    for _ in 0..metadata {
        let len = u64(&mut r)?;
        skip(&mut r, len)?;
        let kind = u32(&mut r)?;
        skip_value(&mut r, kind)?;
    }
    let keep = keep_quant(device);
    let mut resident = 0_u64;
    let mut stored = 0_u64;
    let mut head = 0;
    let mut has_head = false;
    for _ in 0..count {
        let len = u64(&mut r)?;
        let mut name = [0_u8; 256];
        let len = usize::try_from(len)
            .ok()
            .filter(|&n| n <= name.len())
            .ok_or_else(invalid)?;
        r.read_exact(&mut name[..len])?;
        let name = std::str::from_utf8(&name[..len]).map_err(|_| invalid())?;
        let dims = u32(&mut r)?;
        if !(1..=4).contains(&dims) {
            return Err(invalid());
        }
        let k = u64(&mut r)?;
        let mut elements = k;
        for _ in 1..dims {
            elements = elements.checked_mul(u64(&mut r)?).ok_or_else(invalid)?;
        }
        let kind = u32(&mut r)?;
        let _offset = u64(&mut r)?;
        // gguf_reader.cpp / vt dtype block layout, in (elements, bytes).
        let (block, bytes) = match kind {
            0 => (1, 4),
            1 | 30 => (1, 2),
            8 => (32, 34),
            12 => (256, 144),
            13 => (256, 176),
            14 => (256, 210),
            _ => return Err(invalid()),
        };
        if elements == 0 || !elements.is_multiple_of(block) {
            return Err(invalid());
        }
        let disk = (elements / block).checked_mul(bytes).ok_or_else(invalid)?;
        stored = stored.checked_add(disk).ok_or_else(invalid)?;
        let token_embedding = name == "token_embd.weight";
        let output = name == "output.weight";
        // Laguna's embedding, norms and router stay F32; Kolibri keeps F32 norms.
        let f32_weight = match prefix {
            "laguna" => {
                token_embedding
                    || name.contains("norm.weight")
                    || name.ends_with(".ffn_gate_inp.weight")
                    || name.ends_with(".exp_probs_b.bias")
            }
            "kolibri1" => name.contains("norm.weight"),
            _ => false,
        };
        let expanded = elements
            .checked_mul(if f32_weight { 4 } else { 2 })
            .ok_or_else(invalid)?;
        // Qwen3 merges q/k/v and gate/up as BF16 on every backend. Norms
        // also materialize; only these verbatim matmul and gather roles keep blocks.
        let matmul = output
            || name.starts_with("blk.")
                && (name.ends_with(".attn_output.weight") || name.ends_with(".ffn_down.weight"));
        let can_keep = prefix == "qwen3"
            && keep
            && dims == 2
            && k.is_multiple_of(block)
            && (matmul || token_embedding && matches!(device, "cpu" | "cuda" | "rocm"))
            && device != "metal";
        let weight = if can_keep && block > 1 {
            disk
        } else {
            expanded.max(disk)
        };
        resident = resident.checked_add(weight).ok_or_else(invalid)?;
        if token_embedding {
            // Tied F16/BF16 can share; retained blocks or disabled sharing may not.
            head = if can_keep && block > 1 {
                disk
            } else {
                expanded
            };
        }
        has_head |= output;
    }
    if stored != expected || stored == 0 {
        return Err(invalid());
    }
    if !has_head {
        resident = resident.checked_add(head).ok_or_else(invalid)?;
    }
    Ok(resident)
}
