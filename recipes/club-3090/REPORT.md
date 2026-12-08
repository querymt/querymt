# club-3090 conversion report

Converted from https://github.com/noonghunna/club-3090 at commit `577610002f0f6387d0de2d3e35e1398fe4392fad`
by `scripts/recipes/club3090.py` (Apache-2.0; see `recipes/NOTICE`).

- Converted: 6
- Skipped: 234

## Converted

| Recipe | Entry | Status | Serving flags left out |
|--------|-------|--------|------------------------|
| `hauhaucs-35ba3b-dual` | `llamacpp/hauhaucs-35ba3b-dual` | experimental | `-ts 0.55,0.45` |
| `mimo9b-single-vision` | `llamacpp/mimo9b-single-vision` | caveats | - |
| `qwen38-27b-dual-q8kxl` | `llamacpp/qwen38-27b-dual-q8kxl` | experimental | `-sm layer`, `-ts 0.55,0.45` |
| `qwen38-27b-single-iq4xs` | `llamacpp/qwen38-27b-single-iq4xs` | experimental | - |
| `qwen38-27b-swift15-iq3s-mtp` | `llamacpp/qwen38-27b-swift15-iq3s-mtp` | experimental | - |
| `qwen4-35b-a3b-dual-udq4km` | `llamacpp/qwen4-35b-a3b-dual-udq4km` | experimental | `-sm layer`, `-ts 1,1` |

## Skipped

| Entry | Reason |
|-------|--------|
| `beellama/carnice-v2-dual-q8-mtp` | engine not supported (beellama-local) |
| `beellama/carnice-v2-single-q5km-mtp` | engine not supported (beellama-local) |
| `beellama/dflash` | engine not supported (beellama-local) |
| `beellama/gemma-12b-single-q8kxl` | engine not supported (beellama-local) |
| `beellama/gemma-dflash` | engine not supported (beellama-local) |
| `beellama/gemma-dflash-dual` | engine not supported (beellama-local) |
| `beellama/gemma-q8-dflash-dual` | engine not supported (beellama-local) |
| `beellama/qwen-dflash-dual` | engine not supported (beellama-local) |
| `beellama/qwen-mtp-dual` | engine not supported (beellama-local) |
| `beellama/qwopus-coder` | engine not supported (beellama-local) |
| `bucko-vllm/qwen3.8-flash-next-ple-dual` | engine not supported (bucko-vllm) |
| `bucko-vllm/qwen3.8-flash-next-swift15-dual` | engine not supported (bucko-vllm) |
| `exllamav3/qwen38-flash-next-dual-exl3-305-cpumoe` | engine not supported (exllamav3) |
| `exllamav3/qwen38-flash-next-dual-exl3-405-cpumoe` | engine not supported (exllamav3) |
| `ik-llama/apex-fit-q8q5` | engine not supported (llama-cpp-local) |
| `ik-llama/apex-mtp-compact` | engine not supported (llama-cpp-local) |
| `ik-llama/apex-mtp-compact-long` | engine not supported (llama-cpp-local) |
| `ik-llama/apex-mtp-quality-dual` | engine not supported (llama-cpp-local) |
| `ik-llama/byteshape-iq4xs-mtp` | engine not supported (llama-cpp-local) |
| `ik-llama/iq4ks-mtp` | engine not supported (llama-cpp-local) |
| `ik-llama/iq4ks-mtp-vision` | engine not supported (llama-cpp-local) |
| `ik-llama/iq4ks-two-stage` | engine not supported (llama-cpp-local) |
| `ik-llama/ornith35b-dual` | engine not supported (llama-cpp-local) |
| `ik-llama/ornith9b-single` | engine not supported (llama-cpp-local) |
| `ik-llama/prism-pro-dq-dual` | engine not supported (llama-cpp-local) |
| `ik-llama/prism-pro-dq-dual-vision` | engine not supported (llama-cpp-local) |
| `ik-llama/prism-pro-dq-long` | engine not supported (llama-cpp-local) |
| `ik-llama/prism-pro-dq-mtp` | engine not supported (llama-cpp-local) |
| `ik-llama/prism-pro-dq-two-stage` | engine not supported (llama-cpp-local) |
| `llama-cpp-prism/qwen38-27b-single-ternary-mtp` | engine not supported (llama-cpp-prism) |
| `llama-cpp-prism/qwen38-27b-single-ternary-pq2` | engine not supported (llama-cpp-prism) |
| `llamacpp-club3090/deepseek-flash-dual-q8-moecache` | engine not supported (llamacpp-club3090-v1.5) |
| `llamacpp-club3090/deepseek-flash-multi4-q8-moecache` | engine not supported (llamacpp-club3090-v1.5) |
| `llamacpp-club3090/deepseek-flash-vision-dual-q8-moecache` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp-club3090/deepseek-flash-vision-multi4-q8-moecache` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp-club3090/glm53-flash-dual-iq3xxs-moecache` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp-club3090/glm53-flash-dual-iq4xs-moecache` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp-club3090/glm53-flash-dual-q2k-moecache` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp-club3090/glm53-flash-dual-q2k-offload` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp-club3090/glm53-flash-dual-q3km-moecache` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp-club3090/glm53-flash-dual-q3km-offload` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp-club3090/glm53-flash-multi4-iq3xxs-moecache` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp-club3090/glm53-flash-multi4-iq4xs-moecache` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp-club3090/glm53-flash-multi4-q2k-moecache` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp-club3090/glm53-flash-multi4-q2k-offload` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp-club3090/glm53-flash-multi4-q3km-moecache` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp-club3090/glm53-flash-multi4-q3km-offload` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp-club3090/glm53-flash-multi8-iq3xxs-moecache` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp-club3090/glm53-flash-multi8-iq4xs-moecache` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp-club3090/glm53-flash-multi8-q2k-moecache` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp-club3090/glm53-flash-multi8-q2k-offload` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp-club3090/glm53-flash-multi8-q3km-moecache` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp-club3090/glm53-flash-multi8-q3km-offload` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp-club3090/inkling-small-dual-iq4xs-moecache` | engine not supported (llamacpp-club3090-v1.5) |
| `llamacpp-club3090/inkling-small-dual-iq4xs-residency` | engine not supported (llamacpp-club3090-v1.5) |
| `llamacpp-club3090/inkling-small-multi4-iq4xs-moecache` | engine not supported (llamacpp-club3090-v1.5) |
| `llamacpp-club3090/qwen38-flash-next-dual-q4kxl-moecache` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp-club3090/qwen38-flash-next-multi4-q4kxl-moecache` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp-club3090/qwen38-flash-next-multi8-q4kxl-moecache` | engine not supported (llamacpp-club3090-v1.6) |
| `llamacpp/bounded-thinking` | status deprecated |
| `llamacpp/deckard40B-dual-mtp` | status deprecated |
| `llamacpp/deepseek-flash-dual-iq2` | option without a QueryMT counterpart: `--spec-type draft-dspark` |
| `llamacpp/deepseek-flash-dual-q8` | option without a QueryMT counterpart: `--spec-type draft-dspark` |
| `llamacpp/deepseek-flash-multi4-q8` | option without a QueryMT counterpart: `--spec-type draft-dspark` |
| `llamacpp/default` | status deprecated |
| `llamacpp/gemma-12b-single-q8kxl` | option without a QueryMT counterpart: `--override-kv gemma4.context_length=int:262144` |
| `llamacpp/mtp` | status deprecated |
| `llamacpp/mtp-vision` | status deprecated |
| `llamacpp/qwen27b-pi-reasoning-single` | status deprecated |
| `llamacpp/tess-dual-mtp` | status deprecated |
| `llamacpp/vibethinker-3b-single` | status deprecated |
| `qengine/inkling-2-mini-single` | engine not supported (qengine) |
| `qengine/qwen38-27b-dual` | engine not supported (qengine) |
| `qengine/qwen38-27b-multi3` | engine not supported (qengine) |
| `qengine/qwen38-27b-multi4` | engine not supported (qengine) |
| `qengine/qwen38-flash-next-dual` | engine not supported (qengine) |
| `qengine/qwen38-flash-next-multi3` | engine not supported (qengine) |
| `qengine/qwen38-flash-next-multi4` | engine not supported (qengine) |
| `qengine/qwen4-35b-a3b-dual` | engine not supported (qengine) |
| `qengine/qwen4-35b-a3b-dual-autoround` | engine not supported (qengine) |
| `qengine/qwen4-35b-a3b-single` | engine not supported (qengine) |
| `qengine/qwen4-35b-a3b-single-autoround` | engine not supported (qengine) |
| `sgl/nanbeige43-33b-dual` | engine not supported (sglang-stable) |
| `sgl/qwen38-27b-dual-fast` | engine not supported (sglang-stable) |
| `sgl/qwen38-27b-dual-max` | engine not supported (sglang-stable) |
| `sgl/qwen38-27b-dual-superfast` | engine not supported (sglang-stable) |
| `sgl/qwen38-27b-multi4-fast` | engine not supported (sglang-stable) |
| `sgl/qwen38-27b-multi4-max` | engine not supported (sglang-stable) |
| `sgl/qwen38-27b-multi4-superfast` | engine not supported (sglang-stable) |
| `sgl/qwen38-27b-multi4-supermax` | engine not supported (sglang-stable) |
| `sgl/qwen38-27b-multi8-fast` | engine not supported (sglang-stable) |
| `sgl/qwen38-27b-multi8-max` | engine not supported (sglang-stable) |
| `sgl/qwen38-27b-multi8-superfast` | engine not supported (sglang-stable) |
| `sgl/qwen38-27b-multi8-supermax` | engine not supported (sglang-stable) |
| `sgl/qwen38-27b-single-fast` | engine not supported (sglang-stable) |
| `sgl/thinkingcap38-27b-dual-fast` | engine not supported (sglang-stable) |
| `sgl/thinkingcap38-27b-dual-max` | engine not supported (sglang-stable) |
| `sgl/thinkingcap38-27b-dual-superfast` | engine not supported (sglang-stable) |
| `sgl/thinkingcap38-27b-multi4-fast` | engine not supported (sglang-stable) |
| `sgl/thinkingcap38-27b-multi4-max` | engine not supported (sglang-stable) |
| `sgl/thinkingcap38-27b-multi4-superfast` | engine not supported (sglang-stable) |
| `sgl/thinkingcap38-27b-multi4-supermax` | engine not supported (sglang-stable) |
| `sgl/thinkingcap38-27b-multi8-fast` | engine not supported (sglang-stable) |
| `sgl/thinkingcap38-27b-multi8-max` | engine not supported (sglang-stable) |
| `sgl/thinkingcap38-27b-multi8-superfast` | engine not supported (sglang-stable) |
| `sgl/thinkingcap38-27b-multi8-supermax` | engine not supported (sglang-stable) |
| `strata-maya/deepseek41-flash-dual-ista-iq2-xxs` | engine not supported (strata-maya) |
| `strata-maya/deepseek41-flash-dual-maya-s` | engine not supported (strata-maya) |
| `strata-maya/deepseek41-flash-dual-maya-xs` | engine not supported (strata-maya) |
| `strata-maya/deepseek41-flash-dual-ud-iq3-s` | engine not supported (strata-maya) |
| `strata-maya/deepseek41-flash-multi4-ud-iq3-s` | engine not supported (strata-maya) |
| `strata-maya/glm53-flash-dual-maya-l` | engine not supported (strata-maya) |
| `strata-maya/glm53-flash-dual-maya-m` | engine not supported (strata-maya) |
| `strata-maya/glm53-flash-dual-maya-s` | engine not supported (strata-maya) |
| `strata-maya/glm53-flash-dual-maya-s24` | engine not supported (strata-maya) |
| `strata-maya/glm53-flash-multi4-maya-l` | engine not supported (strata-maya) |
| `strata-maya/glm53-flash-multi4-maya-m` | engine not supported (strata-maya) |
| `strata-maya/glm53-flash-multi4-maya-s` | engine not supported (strata-maya) |
| `strata-maya/glm53-flash-multi4-maya-s24` | engine not supported (strata-maya) |
| `strata-maya/glm53-flash-single-maya-l` | engine not supported (strata-maya) |
| `strata-maya/glm53-flash-single-maya-m` | engine not supported (strata-maya) |
| `strata-maya/glm53-flash-single-maya-s` | engine not supported (strata-maya) |
| `strata-maya/hy4-flash-dual-maya-l` | engine not supported (strata-maya) |
| `strata-maya/hy4-flash-dual-maya-m` | engine not supported (strata-maya) |
| `strata-maya/hy4-flash-dual-maya-s` | engine not supported (strata-maya) |
| `strata-maya/hy4-flash-dual-maya-xs` | engine not supported (strata-maya) |
| `strata-maya/hy4-flash-multi3-maya-l` | engine not supported (strata-maya) |
| `strata-maya/hy4-flash-multi3-maya-m` | engine not supported (strata-maya) |
| `strata-maya/hy4-flash-multi3-maya-s` | engine not supported (strata-maya) |
| `strata-maya/hy4-flash-multi3-maya-xs` | engine not supported (strata-maya) |
| `strata-maya/hy4-flash-multi4-maya-l` | engine not supported (strata-maya) |
| `strata-maya/hy4-flash-multi4-maya-m` | engine not supported (strata-maya) |
| `strata-maya/hy4-flash-multi4-maya-s` | engine not supported (strata-maya) |
| `strata-maya/hy4-flash-multi4-maya-xs` | engine not supported (strata-maya) |
| `strata-maya/hy4-flash-single-maya-l` | engine not supported (strata-maya) |
| `strata-maya/hy4-flash-single-maya-m` | engine not supported (strata-maya) |
| `strata-maya/hy4-flash-single-maya-s` | engine not supported (strata-maya) |
| `strata-maya/hy4-flash-single-maya-xs` | engine not supported (strata-maya) |
| `strata-maya/inkling-2-mini-single-ud-q4kxl` | engine not supported (strata-maya) |
| `strata-maya/minimax31-flash-dual-maya-s` | engine not supported (strata-maya) |
| `strata-maya/minimax31-flash-multi4-maya-s` | engine not supported (strata-maya) |
| `strata-maya/minimax31-flash-single-maya-s` | engine not supported (strata-maya) |
| `strata-maya/qwen4-35b-a3b-single-ud-q4kxl` | engine not supported (strata-maya) |
| `strata/inkling-2-mini-sq20-single` | engine not supported (strata) |
| `strata/qwen3.8-flash-next-iq3s-dual` | engine not supported (strata) |
| `strata/qwen3.8-flash-next-iq3s-single` | engine not supported (strata) |
| `strata/qwen3.8-flash-next-swift15-abliterated-iq3s-dual` | engine not supported (strata) |
| `strata/qwen3.8-flash-next-swift15-abliterated-iq3s-multi4` | engine not supported (strata) |
| `strata/qwen3.8-flash-next-swift15-abliterated-iq3s-single` | engine not supported (strata) |
| `strata/qwen3.8-flash-next-ud-iq3xxs-dual` | engine not supported (strata) |
| `strata/qwen3.8-flash-next-ud-iq4xs-dual` | engine not supported (strata) |
| `strata/qwen4-35b-a3b-balanced-single` | engine not supported (strata) |
| `strata/qwen4-35b-a3b-ud-q4kxl-dual` | engine not supported (strata) |
| `vllm-hyperqwen/qwen38-27b-single-ultrafast` | engine not supported (vllm-hyperqwen) |
| `vllm/agents-a1-dual` | engine not supported (vllm-stable) |
| `vllm/diffusiongemma-dual` | engine not supported (vllm-diffusion-gemma) |
| `vllm/dual` | engine not supported (vllm-stable) |
| `vllm/gemma-12b-dual-bf16-mtp` | engine not supported (vllm-stable) |
| `vllm/gemma-12b-qat-w4a16-single` | engine not supported (vllm-gemma4-unified) |
| `vllm/gemma-12b-single-int8-mtp` | engine not supported (vllm-gemma4-unified) |
| `vllm/gemma-26ba4b-dual` | engine not supported (vllm-stable) |
| `vllm/gemma-26ba4b-single` | engine not supported (vllm-gemma-stable) |
| `vllm/gemma-31b-dual` | engine not supported (vllm-stable) |
| `vllm/gemma-31b-multi-google-qat-w4a16` | engine not supported (vllm-stable) |
| `vllm/gemma-31b-qat-w4a16-dual` | engine not supported (vllm-gemma-stable) |
| `vllm/gemma-bf16-mtp` | engine not supported (vllm-gemma-stable) |
| `vllm/gemma-int8-mtp` | engine not supported (vllm-gemma-stable) |
| `vllm/gemma-mtp-tp1` | engine not supported (vllm-gemma-stable) |
| `vllm/inkling-2-mini-dual-fast` | engine not supported (vllm-inkling) |
| `vllm/inkling-2-mini-single-fast` | engine not supported (vllm-inkling) |
| `vllm/inkling-2-mini-single-max` | engine not supported (vllm-inkling) |
| `vllm/minimal` | engine not supported (vllm-stable) |
| `vllm/nanbeige43-33b-dual` | engine not supported (vllm-stable) |
| `vllm/nemotron-75b-dual-w4a16` | engine not supported (vllm-stable) |
| `vllm/nemotron-75b-multi-mtp` | engine not supported (vllm-stable) |
| `vllm/qwen-27b-dual-balanced` | engine not supported (vllm-stable) |
| `vllm/qwen-27b-dual-fast` | engine not supported (vllm-stable) |
| `vllm/qwen-27b-dual-lmcache` | engine not supported (vllm-lmcache) |
| `vllm/qwen-27b-dual-max` | engine not supported (vllm-stable) |
| `vllm/qwen-27b-dual-nvfp4` | engine not supported (vllm-stable) |
| `vllm/qwen-27b-multi-fast` | engine not supported (vllm-stable) |
| `vllm/qwen-27b-multi-max` | engine not supported (vllm-stable) |
| `vllm/qwen-27b-single-nvfp4` | engine not supported (vllm-stable) |
| `vllm/qwen-35b-a3b-dual` | engine not supported (vllm-stable) |
| `vllm/qwen-35b-a3b-dual-nvfp4` | engine not supported (vllm-stable) |
| `vllm/qwen-35b-a3b-dual-nvfp4-fast` | engine not supported (vllm-stable) |
| `vllm/qwen-35b-a3b-single-nvfp4` | engine not supported (vllm-stable) |
| `vllm/qwen-a3b-preview-single` | engine not supported (vllm-stable) |
| `vllm/qwen-agentworld-35b-a3b-dual-awq-int4` | engine not supported (vllm-stable) |
| `vllm/qwen38-27b-dual-fast` | engine not supported (vllm-stable) |
| `vllm/qwen38-27b-dual-max` | engine not supported (vllm-stable) |
| `vllm/qwen38-27b-dual-nvfp4` | engine not supported (vllm-stable) |
| `vllm/qwen38-27b-dual-superfast` | engine not supported (vllm-stable) |
| `vllm/qwen38-27b-dual-supermax` | engine not supported (vllm-stable) |
| `vllm/qwen38-27b-dual-ultrafast` | engine not supported (vllm-stable) |
| `vllm/qwen38-27b-dual-ultramax` | engine not supported (vllm-stable) |
| `vllm/qwen38-27b-multi4-fast` | engine not supported (vllm-stable) |
| `vllm/qwen38-27b-multi4-max` | engine not supported (vllm-stable) |
| `vllm/qwen38-27b-multi4-superfast` | engine not supported (vllm-stable) |
| `vllm/qwen38-27b-multi4-supermax` | engine not supported (vllm-stable) |
| `vllm/qwen38-27b-multi4-ultrafast` | engine not supported (vllm-stable) |
| `vllm/qwen38-27b-multi4-ultramax` | engine not supported (vllm-stable) |
| `vllm/qwen38-27b-multi8-fast` | engine not supported (vllm-stable) |
| `vllm/qwen38-27b-multi8-max` | engine not supported (vllm-stable) |
| `vllm/qwen38-27b-multi8-superfast` | engine not supported (vllm-stable) |
| `vllm/qwen38-27b-multi8-supermax` | engine not supported (vllm-stable) |
| `vllm/qwen38-27b-multi8-ultrafast` | engine not supported (vllm-stable) |
| `vllm/qwen38-27b-multi8-ultramax` | engine not supported (vllm-stable) |
| `vllm/qwen38-27b-single-fast` | engine not supported (vllm-stable) |
| `vllm/qwen38-27b-single-nvfp4` | engine not supported (vllm-stable) |
| `vllm/qwen38-flash-next-dual` | engine not supported (vllm-stable) |
| `vllm/qwen4-35b-a3b-single-fast` | engine not supported (vllm-qwen4) |
| `vllm/tess-dual-nvfp4` | engine not supported (vllm-stable) |
| `vllm/tess-dual-w4a16` | engine not supported (vllm-stable) |
| `vllm/thinkingcap-dual-w4a8` | engine not supported (vllm-stable) |
| `vllm/thinkingcap38-27b-dual-fast` | engine not supported (vllm-stable) |
| `vllm/thinkingcap38-27b-dual-max` | engine not supported (vllm-stable) |
| `vllm/thinkingcap38-27b-dual-superfast` | engine not supported (vllm-stable) |
| `vllm/thinkingcap38-27b-dual-supermax` | engine not supported (vllm-stable) |
| `vllm/thinkingcap38-27b-dual-ultrafast` | engine not supported (vllm-stable) |
| `vllm/thinkingcap38-27b-dual-ultramax` | engine not supported (vllm-stable) |
| `vllm/thinkingcap38-27b-multi4-fast` | engine not supported (vllm-stable) |
| `vllm/thinkingcap38-27b-multi4-max` | engine not supported (vllm-stable) |
| `vllm/thinkingcap38-27b-multi4-superfast` | engine not supported (vllm-stable) |
| `vllm/thinkingcap38-27b-multi4-supermax` | engine not supported (vllm-stable) |
| `vllm/thinkingcap38-27b-multi4-ultrafast` | engine not supported (vllm-stable) |
| `vllm/thinkingcap38-27b-multi4-ultramax` | engine not supported (vllm-stable) |
| `vllm/thinkingcap38-27b-multi8-fast` | engine not supported (vllm-stable) |
| `vllm/thinkingcap38-27b-multi8-max` | engine not supported (vllm-stable) |
| `vllm/thinkingcap38-27b-multi8-superfast` | engine not supported (vllm-stable) |
| `vllm/thinkingcap38-27b-multi8-supermax` | engine not supported (vllm-stable) |
| `vllm/thinkingcap38-27b-multi8-ultrafast` | engine not supported (vllm-stable) |
| `vllm/thinkingcap38-27b-multi8-ultramax` | engine not supported (vllm-stable) |
| `vllm/vibethinker-3b-single` | engine not supported (vllm-stable) |
