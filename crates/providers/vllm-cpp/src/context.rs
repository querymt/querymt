//! Pre-load context sizing. Memory readings are snapshots, not reservations.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path};

use querymt::error::LLMError;
use serde_json::Value;

use crate::config::{VllmCppConfig, invalid};
use crate::model::{derived_num_blocks, native_block_size};

const RESERVE: u64 = 1024 * 1024 * 1024;
const CEILING: u32 = 32768;

pub(crate) fn cannot_fit(reason: impl std::fmt::Display) -> LLMError {
    invalid(format_args!(
        "cannot fit context automatically: {reason}; try an explicit smaller size, e.g. `max_model_len = 4096` (not guaranteed to fit)"
    ))
}

pub(crate) fn read_json(path: &Path) -> Result<Value, LLMError> {
    let data = fs::read(path).map_err(|e| cannot_fit(format_args!("{}: {e}", path.display())))?;
    serde_json::from_slice(&data).map_err(|e| cannot_fit(format_args!("{}: {e}", path.display())))
}

fn snapshot_bytes(dir: &Path) -> Result<u64, LLMError> {
    let index = dir.join("model.safetensors.index.json");
    let names = if index.try_exists().map_err(cannot_fit)? {
        let doc = read_json(&index)?;
        let map = doc["weight_map"]
            .as_object()
            .filter(|m| !m.is_empty())
            .ok_or_else(|| cannot_fit("missing safetensors weight_map"))?;
        map.values()
            .map(|name| {
                name.as_str()
                    .filter(|n| {
                        n.ends_with(".safetensors")
                            && Path::new(n)
                                .components()
                                .all(|c| matches!(c, Component::Normal(_)))
                    })
                    .map(str::to_owned)
                    .ok_or_else(|| cannot_fit("invalid safetensors weight_map entry"))
            })
            .collect::<Result<BTreeSet<_>, _>>()?
    } else {
        BTreeSet::from(["model.safetensors".to_owned()])
    };
    names.into_iter().try_fold(0_u64, |sum, name| {
        let meta =
            fs::metadata(dir.join(&name)).map_err(|e| cannot_fit(format_args!("{name}: {e}")))?;
        if !meta.is_file() || meta.len() == 0 {
            return Err(cannot_fit(format_args!("missing weights in {name}")));
        }
        sum.checked_add(meta.len())
            .ok_or_else(|| cannot_fit("weight size overflow"))
    })
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Budget {
    Host(u64),

    Shared { ram: u64, free: Option<u64> },

    Discrete { ram: u64, free: u64 },
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Estimate {
    trained: u32,
    weights: u64,
    block: u64,
}

fn block_bytes(layers: u64, heads: u64, width: u64) -> Result<u64, LLMError> {
    // K and V can each be as wide as f32, independently of the weights.
    [u64::from(native_block_size()), layers, heads, width, 2, 4]
        .into_iter()
        .try_fold(1_u64, u64::checked_mul)
        .ok_or_else(|| cannot_fit("KV block size overflow"))
}

impl Estimate {
    pub(crate) fn gguf(
        path: &Path,
        metadata: &vllm_cpp::GgufTextMetadata,
    ) -> Result<Self, LLMError> {
        if metadata.architecture.as_deref() != Some("qwen3") {
            return Err(cannot_fit(
                "GGUF architecture has no supported cache/weight estimate",
            ));
        }
        let trained = metadata
            .context_length
            .and_then(|n| u32::try_from(n.get()).ok())
            .ok_or_else(|| cannot_fit("missing or invalid GGUF context_length"))?;
        let width = metadata
            .head_width
            .or_else(|| {
                let embedding = metadata.embedding_width?.get();
                let heads = metadata.attention_head_count?.get();
                if !embedding.is_multiple_of(heads) {
                    return None;
                }
                std::num::NonZeroU64::new(embedding / heads)
            })
            .ok_or_else(|| cannot_fit("missing or ambiguous GGUF head width"))?
            .get();
        let layers = metadata
            .layer_count
            .ok_or_else(|| cannot_fit("missing GGUF layer count"))?
            .get();
        let heads = metadata
            .kv_head_count
            .ok_or_else(|| cannot_fit("missing GGUF KV head count"))?
            .get();
        let tensors = metadata
            .tensor_bytes
            .filter(|bytes| *bytes != 0)
            .ok_or_else(|| cannot_fit("missing GGUF tensor bytes"))?;
        let on_disk = fs::metadata(path).map_err(cannot_fit)?.len();
        // Bound sub-byte GGUF tensors widened to BF16, allowing up to 16x at one bit per element.
        let weights = on_disk
            .checked_add(
                tensors
                    .checked_mul(16)
                    .ok_or_else(|| cannot_fit("GGUF weight size overflow"))?,
            )
            .ok_or_else(|| cannot_fit("GGUF weight size overflow"))?;
        Ok(Self {
            trained,
            weights,
            block: block_bytes(layers, heads, width)?,
        })
    }

    pub(crate) fn snapshot(dir: &Path, config: &Value) -> Result<Self, LLMError> {
        let text = config.get("text_config").unwrap_or(config);
        let positive = |key: &str| {
            text[key]
                .as_u64()
                .filter(|n| *n > 0)
                .ok_or_else(|| cannot_fit(format_args!("missing or invalid {key}")))
        };
        let trained = u32::try_from(positive("max_position_embeddings")?)
            .map_err(|_| cannot_fit("invalid max_position_embeddings"))?;
        if config
            .get("max_position_embeddings")
            .is_some_and(|outer| *outer != trained)
        {
            return Err(cannot_fit("ambiguous max_position_embeddings"));
        }
        // Do not price recurrent state, MLA or quantized weights as dense BF16.
        if [config, text].iter().any(|doc| {
            [
                "quantization_config",
                "kv_lora_rank",
                "linear_num_key_heads",
                "ssm_state_size",
                "mamba_d_state",
                "layer_types",
            ]
            .iter()
            .any(|k| !doc[k].is_null())
        }) {
            return Err(cannot_fit("unknown cache groups or resident weight format"));
        }
        let width = if text.get("head_dim").is_some() {
            positive("head_dim")?
        } else {
            let hidden = positive("hidden_size")?;
            let heads = positive("num_attention_heads")?;
            if !hidden.is_multiple_of(heads) {
                return Err(cannot_fit("ambiguous attention head width"));
            }
            hidden / heads
        };
        // Allow ordinary 16-bit tensors to widen to 32 bits at load.
        let weights = snapshot_bytes(dir)?
            .checked_mul(2)
            .ok_or_else(|| cannot_fit("weight size overflow"))?;
        let block = block_bytes(
            positive("num_hidden_layers")?,
            positive("num_key_value_heads")?,
            width,
        )?;
        Ok(Self {
            trained,
            weights,
            block,
        })
    }

    pub(crate) fn fit(
        self,
        cfg: &VllmCppConfig,
        budget: Budget,
    ) -> Result<(u32, &'static str), LLMError> {
        let base = self
            .weights
            .checked_add(RESERVE)
            .ok_or_else(|| cannot_fit("weight size overflow"))?;
        let available = match budget {
            Budget::Host(ram) => ram,

            Budget::Shared { ram, free } => ram.min(free.unwrap_or(ram)),

            Budget::Discrete { ram, free } => {
                if ram < base {
                    return Err(cannot_fit(format_args!(
                        "host RAM {ram} bytes below weight staging and reserve {base} bytes"
                    )));
                }
                free
            }
        };
        if available == 0 {
            return Err(cannot_fit("free memory unavailable"));
        }
        let first = self.trained.min(CEILING);
        let candidates =
            std::iter::once(first).chain([16384, 8192].into_iter().filter(|n| *n < first));
        for len in candidates {
            let needed = derived_num_blocks(len, cfg.max_num_seqs, native_block_size())
                .and_then(|n| u64::try_from(n).ok())
                .ok_or_else(|| cannot_fit("block count overflow"))?;
            let blocks = cfg.num_blocks.map_or(needed, u64::from);
            let bytes = if let Some(bytes) = cfg.kv_cache_memory_bytes {
                if bytes / self.block < needed {
                    continue;
                }
                bytes
            } else {
                if blocks < needed {
                    continue;
                }
                self.block
                    .checked_mul(blocks)
                    .ok_or_else(|| cannot_fit("KV pool size overflow"))?
            };
            if base
                .checked_add(bytes)
                .is_some_and(|total| total <= available)
            {
                let origin = if len < first {
                    "memory-limited"
                } else if len < self.trained {
                    "capped"
                } else {
                    "trained"
                };
                log::info!(
                    "vllm_cpp estimate (bytes): weights {}, KV {bytes}, reserve {RESERVE}, available {available}",
                    self.weights
                );
                return Ok((len, origin));
            }
        }
        Err(cannot_fit(format_args!(
            "insufficient memory or KV capacity: {available} bytes available, {} weight bytes plus KV pool and 1024 MiB reserve, num_blocks {:?}, kv_cache_memory_bytes {:?}",
            self.weights, cfg.num_blocks, cfg.kv_cache_memory_bytes
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const MIB: u64 = 1 << 20;

    #[test]
    fn memory_reduces_the_reported_window() {
        let estimate = Estimate {
            trained: 40960,
            weights: MIB,
            block: MIB,
        };
        let cfg = |extra: Value| {
            let mut cfg = json!({"model":"o/r"});
            cfg.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            VllmCppConfig::from_json(&cfg.to_string()).unwrap()
        };
        for (extra, blocks, expected) in [
            (json!({}), 1025, 32768),
            (json!({}), 1024, 16384),
            (json!({}), 513, 16384),
            (json!({}), 512, 8192),
            (json!({}), 257, 8192),
            (json!({"max_num_seqs":2}), 1025, 16384),
            (json!({"num_blocks":512}), 512, 8192),
            (json!({"kv_cache_memory_bytes":513*MIB}), 513, 16384),
        ] {
            let available = (1025 + blocks) * MIB;
            let (len, origin) = estimate.fit(&cfg(extra), Budget::Host(available)).unwrap();
            assert_eq!(len, expected);
            assert_eq!(
                origin,
                if len == 32768 {
                    "capped"
                } else {
                    "memory-limited"
                }
            );
        }
        for (extra, blocks) in [
            (json!({}), 257),
            (json!({"num_blocks":513}), 513),
            (json!({"kv_cache_memory_bytes":513*MIB}), 513),
        ] {
            assert!(
                estimate
                    .fit(&cfg(extra), Budget::Host((1025 + blocks) * MIB - 1))
                    .is_err()
            );
        }
        let cfg = cfg(json!({}));
        let required = (1025 + 257) * MIB;
        for budget in [
            Budget::Shared {
                ram: required,
                free: Some(required - 1),
            },
            Budget::Shared {
                ram: required - 1,
                free: Some(required),
            },
            Budget::Discrete {
                ram: required,
                free: 0,
            },
            Budget::Discrete {
                ram: 1025 * MIB - 1,
                free: required,
            },
        ] {
            assert!(estimate.fit(&cfg, budget).is_err());
        }
        for budget in [
            Budget::Shared {
                ram: required,
                free: None,
            },
            Budget::Shared {
                ram: required,
                free: Some(required),
            },
            Budget::Discrete {
                ram: 1025 * MIB,
                free: required,
            },
        ] {
            assert_eq!(estimate.fit(&cfg, budget).unwrap().0, 8192);
        }
        for estimate in [
            Estimate {
                weights: u64::MAX,
                ..estimate
            },
            Estimate {
                block: u64::MAX,
                ..estimate
            },
        ] {
            assert!(estimate.fit(&cfg, Budget::Host(u64::MAX)).is_err());
        }
    }

    #[test]
    fn snapshot_counts_only_indexed_weights_once() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, data: &[u8]| std::fs::write(dir.path().join(name), data).unwrap();
        write("model.safetensors", &[1; 128]);
        assert_eq!(snapshot_bytes(dir.path()).unwrap(), 128);
        write(
            "model.safetensors.index.json",
            br#"{"weight_map":{"a":"1.safetensors","b":"1.safetensors","c":"2.safetensors"}}"#,
        );
        write("1.safetensors", &[1; 100]);
        assert!(snapshot_bytes(dir.path()).is_err());
        write("2.safetensors", &[1; 200]);
        assert_eq!(snapshot_bytes(dir.path()).unwrap(), 300);
        write("model.safetensors.index.json", br#"{"weight_map":{}}"#);
        assert!(snapshot_bytes(dir.path()).is_err());
    }

    #[test]
    fn unknown_training_length_needs_an_explicit_size() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("model.safetensors"), [1; 128]).unwrap();
        let mut cfg = json!({"num_hidden_layers":2,"num_key_value_heads":4,"head_dim":128, "max_position_embeddings":40960});
        let estimate = |value: &Value| Estimate::snapshot(dir.path(), value);
        let e = estimate(&cfg).unwrap();
        assert_eq!(e.trained, 40960);
        assert_eq!(e.block, 32 * 2 * 4 * 128 * 2 * 4);
        for patch in [
            json!({"max_position_embeddings":0}),
            json!({"max_position_embeddings":null}),
            json!({"max_position_embeddings":"40960"}),
            json!({"text_config":{"max_position_embeddings":2048}}),
            json!({"head_dim":0}),
            json!({"num_key_value_heads":null}),
            json!({"num_hidden_layers":u64::MAX}),
            json!({"layer_types":["full_attention","linear_attention"]}),
            json!({"kv_lora_rank":64}),
        ] {
            let mut bad = cfg.clone();
            bad.as_object_mut()
                .unwrap()
                .extend(patch.as_object().unwrap().clone());
            assert!(estimate(&bad).is_err(), "{bad}");
        }
        cfg.as_object_mut()
            .unwrap()
            .remove("max_position_embeddings");
        assert!(estimate(&cfg).is_err());
    }
}
