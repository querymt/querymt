//! Pre-load context sizing. Memory readings are snapshots, not reservations.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path};

use querymt::error::LLMError;
use serde_json::Value;

use crate::config::{VllmCppConfig, invalid};
use crate::model::{derived_num_blocks, native_block_size};

pub(crate) mod gguf;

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
    UnknownDevice { ram: u64 },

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
    // Native ResolveKvCacheDType uses BF16 (or F16), unless explicitly set to F32.
    let storage = if std::env::var_os("VT_KV_CACHE_F32")
        .is_some_and(|s| s.as_encoded_bytes().starts_with(b"1"))
    {
        4
    } else {
        2
    };
    [
        u64::from(native_block_size()),
        layers,
        heads,
        width,
        2,
        storage,
    ]
    .into_iter()
    .try_fold(1_u64, u64::checked_mul)
    .ok_or_else(|| cannot_fit("KV block size overflow"))
}

impl Estimate {
    pub(crate) fn gguf(
        path: &Path,
        metadata: &vllm_cpp::GgufTextMetadata,
        device: &str,
    ) -> Result<Self, LLMError> {
        let prefix = metadata.architecture.as_deref().unwrap_or_default();
        if !gguf::architecture(prefix).is_some_and(|(_, ordinary_kv)| ordinary_kv) {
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
        let weights = gguf::resident_bytes(path, prefix, device, tensors).map_err(cannot_fit)?;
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
        let layers = positive("num_hidden_layers")?;
        let registry = config["architectures"][0].as_str();
        // SlidingWindowSpec stores the same K/V geometry and admits no more
        // blocks than a full layer. Indexed Kolibri layers use FullAttentionSpec.
        // Do not price recurrent state, MLA or quantized weights as dense BF16.
        if [config, text].iter().any(|doc| {
            [
                "quantization_config",
                "kv_lora_rank",
                "linear_num_key_heads",
                "ssm_state_size",
                "mamba_d_state",
            ]
            .iter()
            .any(|k| !doc[k].is_null())
                || (!doc["layer_types"].is_null()
                    && !doc["layer_types"].as_array().is_some_and(|types| {
                        types.len() as u64 == layers
                            && types.iter().all(|layer| match layer.as_str() {
                                Some("full_attention" | "sliding_attention") => true,
                                Some("indexed_attention") => {
                                    registry == Some("Kolibri1ForCausalLM")
                                }
                                _ => false,
                            })
                    }))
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
        // Dense loaders keep BF16, convert supported F16 to BF16 at equal
        // width, and do not widen ordinary F32 checkpoint weights.
        let weights = snapshot_bytes(dir)?;
        let block = block_bytes(layers, positive("num_key_value_heads")?, width)?;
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
        let unknown_device = matches!(budget, Budget::UnknownDevice { .. });
        let available = match budget {
            Budget::Host(ram) => ram,

            Budget::Shared { ram, free } => ram.min(free.unwrap_or(ram)),

            Budget::Discrete { ram, .. } | Budget::UnknownDevice { ram } => {
                if ram < base {
                    return Err(cannot_fit(format_args!(
                        "host RAM {ram} bytes below weight staging and reserve {base} bytes"
                    )));
                }
                match budget {
                    Budget::Discrete { free, .. } => free,
                    _ => ram,
                }
            }
        };
        if available == 0 {
            return Err(cannot_fit("free memory unavailable"));
        }
        let first = self
            .trained
            .min(if unknown_device { 8192 } else { CEILING });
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
            if unknown_device {
                log::warn!(
                    "vllm_cpp: free device memory is unknown; using {len} context tokens; set `max_model_len` to raise it"
                );
                return Ok((
                    len,
                    "free device memory is unknown; set `max_model_len` to raise it",
                ));
            }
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
        if unknown_device {
            return Err(cannot_fit(format_args!(
                "the configured KV pool cannot hold {first} context tokens with free device memory unknown"
            )));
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
    #[ignore = "needs local Qwen3-0.6B safetensors and Q8_0 checkpoints"]
    fn estimates_for_cpu_rss_comparison() {
        let snapshot = std::path::PathBuf::from(std::env::var_os("QMT_TEST_SAFETENSORS").unwrap());
        let gguf = std::path::PathBuf::from(std::env::var_os("QMT_TEST_GGUF").unwrap());
        let snapshot = Estimate::snapshot(
            &snapshot,
            &read_json(&snapshot.join("config.json")).unwrap(),
        )
        .unwrap();
        let gguf = Estimate::gguf(
            &gguf,
            &vllm_cpp::read_gguf_text_metadata(&gguf).unwrap(),
            "cpu",
        )
        .unwrap();
        for (format, estimate) in [("safetensors", snapshot), ("Q8_0", gguf)] {
            let kv = estimate.block * 257;
            let total = estimate.weights + kv + RESERVE;
            println!(
                "{format}: weights={} kv={kv} reserve={RESERVE} total={total} bytes",
                estimate.weights
            );
        }
    }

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
    fn ordinary_bf16_snapshots_fit_realistic_budgets() {
        const GIB: u64 = 1 << 30;
        let dir = tempfile::tempdir().unwrap();
        let weights = fs::File::create(dir.path().join("model.safetensors")).unwrap();
        let cfg = VllmCppConfig::from_json(r#"{"model":"o/r"}"#).unwrap();
        // 8B BF16, 32 layers and eight KV heads: 16 GB of weights, 4 GiB
        // of KV at 32K. 22 GiB free on a 24 GiB discrete card suffices.
        weights.set_len(16_000_000_000).unwrap();
        let mut checkpoint = json!({"architectures":["Qwen3ForCausalLM"], "dtype":"bfloat16",
            "num_hidden_layers":32,"num_key_value_heads":8,"head_dim":128,"max_position_embeddings":40960,
            "layer_types":vec!["full_attention";32]});
        let model = Estimate::snapshot(dir.path(), &checkpoint).unwrap();
        assert_eq!(
            model
                .fit(
                    &cfg,
                    Budget::Discrete {
                        ram: 32 * GIB,
                        free: 22 * GIB
                    }
                )
                .unwrap()
                .0,
            32768
        );
        // Same model on 16 GiB unified memory, of which only 10 GiB is free.
        let err = model
            .fit(
                &cfg,
                Budget::Shared {
                    ram: 10 * GIB,
                    free: None,
                },
            )
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("insufficient memory") && err.contains("16000000000 weight bytes"),
            "{err}"
        );
        // 0.6B BF16 (Qwen3), on an 8 GiB machine with 4 GiB free.
        weights.set_len(1_503_300_328).unwrap();
        checkpoint["num_hidden_layers"] = 28.into();
        checkpoint["layer_types"] = json!(vec!["full_attention"; 28]);
        let model = Estimate::snapshot(dir.path(), &checkpoint).unwrap();
        assert_eq!(
            model.fit(&cfg, Budget::Host(4 * GIB)).unwrap(),
            (8192, "memory-limited")
        );
        checkpoint["layer_types"][0] = json!("sliding_attention");
        let sliding = Estimate::snapshot(dir.path(), &checkpoint).unwrap();
        assert_eq!(sliding.block, model.block);
    }

    #[test]
    fn qwen3_8b_q4k_is_refused_with_6_gib_free_on_an_8_gib_device() {
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let string = |header: &mut Vec<u8>, name: &str| {
            header.extend((name.len() as u64).to_le_bytes());
            header.extend(name.as_bytes());
        };
        let mut header = b"GGUF".to_vec();
        header.extend(3_u32.to_le_bytes());
        header.extend(2_u64.to_le_bytes());
        header.extend(5_u64.to_le_bytes());
        string(&mut header, "general.architecture");
        header.extend(8_u32.to_le_bytes());
        string(&mut header, "qwen3");
        for (key, value) in [
            ("qwen3.context_length", 40960_u32),
            ("qwen3.block_count", 32),
            ("qwen3.attention.head_count_kv", 8),
            ("qwen3.attention.key_length", 128),
        ] {
            string(&mut header, key);
            header.extend(4_u32.to_le_bytes());
            header.extend(value.to_le_bytes());
        }
        // 5B elements merged into BF16 and 3B retained Q4_K (144 bytes / 256).
        for (name, rows, offset) in [
            ("blk.0.ffn_gate.weight", 19_531_250_u64, 0_u64),
            ("blk.0.ffn_down.weight", 11_718_750, 2_812_500_000),
        ] {
            string(&mut header, name);
            header.extend(2_u32.to_le_bytes());
            header.extend(256_u64.to_le_bytes());
            header.extend(rows.to_le_bytes());
            header.extend(12_u32.to_le_bytes());
            header.extend(offset.to_le_bytes());
        }
        header.resize(header.len().next_multiple_of(32), 0);
        file.write_all(&header).unwrap();
        file.as_file()
            .set_len(header.len() as u64 + 4_500_000_000)
            .unwrap();
        let metadata = vllm_cpp::read_gguf_text_metadata(file.path()).unwrap();
        for device in ["cpu", "cuda", "rocm", "vulkan"] {
            let model = Estimate::gguf(file.path(), &metadata, device).unwrap();
            assert_eq!(model.weights, 11_687_500_000, "{device}");
        }
        let metal = Estimate::gguf(file.path(), &metadata, "metal").unwrap();
        assert_eq!(metal.weights, 16_000_000_000);
        let model = Estimate::gguf(file.path(), &metadata, "cuda").unwrap();
        let cfg = VllmCppConfig::from_json(r#"{"model":"o/r"}"#).unwrap();
        let err = model
            .fit(
                &cfg,
                Budget::Shared {
                    ram: 8 << 30,
                    free: Some(6 << 30),
                },
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("11687500000 weight bytes"), "{err}");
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
        assert_eq!(e.block, 32 * 2 * 4 * 128 * 2 * 2);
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
