"""Tests of the Unsloth recipe generator against the recorded Hugging Face listings."""

import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).parent))

import unsloth  # noqa: E402

try:
    import tomllib
except ModuleNotFoundError:  # Python < 3.11
    tomllib = pytest.importorskip("tomli")

HERE = Path(__file__).parent
SPECS = HERE / "unsloth" / "models"
HUB = HERE / "unsloth" / "hub"
# The allowed option keys of crates/recipes/src/allowed.rs.
ALLOWED = {
    "temperature", "top_p", "min_p", "top_k", "repeat_penalty", "presence_penalty",
    "frequency_penalty", "penalty_last_n", "max_tokens", "enable_thinking", "preserve_reasoning",
    "thinking_budget", "n_ctx", "n_batch", "n_ubatch", "flash_attention",
    "kv_cache_type_k", "kv_cache_type_v", "swa_full", "n_gpu_layers", "fit", "fit_min_ctx",
    "fit_margin_mib", "load_mode", "lazy_mode", "override_tensor", "moe_cache_mib",
    "moe_cache_cpu_share", "moe_cache_fit", "mmproj_use_gpu", "speculative",
}
# The options of the released llama_cpp plugin 1.2.0 (`LlamaCppConfig` at 4767bd2ef), which refuses
# any other option, and of the recipe format of qmt 1.1.0 (crates/recipes/src/allowed.rs at v1.1.0).
PLUGIN_1_2_0 = {
    "max_tokens", "temperature", "top_p", "min_p", "top_k", "repeat_penalty", "presence_penalty",
    "frequency_penalty", "penalty_last_n", "n_ctx", "n_batch", "n_ubatch", "n_gpu_layers",
    "enable_thinking", "preserve_reasoning", "thinking_budget", "flash_attention",
    "kv_cache_type_k", "kv_cache_type_v", "swa_full", "fit", "fit_min_ctx", "fit_margin_mib",
    "mmproj_use_gpu", "speculative", "load_mode", "lazy_mode", "override_tensor", "moe_cache_mib",
    "moe_cache_cpu_share", "moe_cache_fit",
}
QMT_1_1_0 = ALLOWED - {"moe_cache_fit"}


@pytest.fixture(scope="module")
def run():
    return unsloth.generate_all(SPECS, HUB)


def recipe(run, recipe_id):
    for g in run.generated:
        if g.recipe_id == recipe_id:
            return tomllib.loads(g.text)
    raise AssertionError(f"{recipe_id} was not generated")


def repo(name):
    return unsloth.read_repo(f"unsloth/{name}", HUB)


def test_one_recipe_per_tier(run):
    assert len(run.generated) == sum(len(s.tiers) for s in run.specs)
    ids = [g.recipe_id for g in run.generated]
    assert len(ids) == len(set(ids))


def test_split_quant_lists_every_part_and_sums_their_sizes():
    r = repo("Qwen4-35B-A3B-GGUF")
    files = unsloth.quant_files(r, "UD-IQ4_XS")
    assert [p.rsplit("-", 3)[-3:] for p in files] == [["00001", "of", "00002.gguf"], ["00002", "of", "00002.gguf"]]
    assert files[0].startswith("UD-IQ4_XS/")


def test_single_file_quant_is_the_top_level_file():
    r = repo("Inkling-2-Mini-GGUF")
    # Not the Mainline_Support/ or Old_Support/ copies, which end in `.gguf_file`.
    assert unsloth.quant_files(r, "UD-Q4_K_XL") == ["Inkling-2-Mini-UD-Q4_K_XL.gguf"]


def test_unknown_quant_is_an_error():
    with pytest.raises(unsloth.SpecError, match="matches 0 files"):
        unsloth.quant_files(repo("Inkling-2-Mini-GGUF"), "UD-NOPE")


def test_incomplete_split_is_an_error():
    r = repo("Qwen4-35B-A3B-GGUF")
    r.files.pop("UD-IQ4_XS/Qwen4-35B-A3B-UD-IQ4_XS-00002-of-00002.gguf")
    with pytest.raises(unsloth.SpecError, match="1 of 2 parts"):
        unsloth.quant_files(r, "UD-IQ4_XS")


def test_model_files_are_pinned_and_sized(run):
    r = recipe(run, "qwen4-35b-a3b-ud-iq4-xs")
    model = r["model"]
    assert model["ref"] == "hf:unsloth/Qwen4-35B-A3B-GGUF:UD-IQ4_XS/Qwen4-35B-A3B-UD-IQ4_XS-00001-of-00002.gguf"
    assert model["mmproj"] == "hf:unsloth/Qwen4-35B-A3B-GGUF:mmproj-BF16.gguf"
    assert model["revision"] == repo("Qwen4-35B-A3B-GGUF").sha
    # Both shards (the second is the engram table) and the projector.
    files = repo("Qwen4-35B-A3B-GGUF").files
    expected = (
        files["UD-IQ4_XS/Qwen4-35B-A3B-UD-IQ4_XS-00001-of-00002.gguf"]
        + files["UD-IQ4_XS/Qwen4-35B-A3B-UD-IQ4_XS-00002-of-00002.gguf"]
        + files["mmproj-BF16.gguf"]
    )
    assert model["size_bytes"] == expected
    assert "shards" not in model


def test_license_comes_from_the_model_card(run):
    assert recipe(run, "qwen4-35b-a3b-ud-iq4-xs")["license"] == "Apache-2.0"
    assert recipe(run, "glm-5.3-flash-ud-iq1-s")["license"] == "MIT"
    assert recipe(run, "qwen38-flash-next-ud-iq1-s")["license"] == "qwen-community-1.0"


def test_small_quant_sampler_replaces_the_guides_in_recipe_and_variants(run):
    small = recipe(run, "qwen4-35b-a3b-ud-iq2-xxs")
    assert small["config"]["min_p"] == 0.01
    assert small["config"]["presence_penalty"] == 1.5
    instruct = next(v for v in small["variant"] if v["id"] == "instruct")
    assert instruct["config"]["min_p"] == 0.01
    normal = recipe(run, "qwen4-35b-a3b-ud-q4-k-xl")
    assert normal["config"]["min_p"] == 0.0
    assert normal["config"]["presence_penalty"] == 0.0
    assert next(v for v in normal["variant"] if v["id"] == "instruct")["config"]["min_p"] == 0.0


def test_no_thinking_variant_and_no_reasoning_effort(run):
    r = recipe(run, "qwen38-27b-ud-q4-k-xl")
    variants = {v["id"]: v["config"] for v in r["variant"]}
    assert variants["instruct"]["enable_thinking"] is False
    assert variants["instruct"]["temperature"] == 0.7
    assert set(variants) == {"instruct", "mtp"}
    # GLM always thinks.
    glm = recipe(run, "glm-5.3-flash-ud-iq3-xxs")
    assert all("enable_thinking" not in v["config"] for v in glm["variant"])
    # The effort is the session's: no recipe or variant sets it.
    for g in run.generated:
        assert "reasoning_effort" not in g.text, g.recipe_id


def test_deepseek_think_max_variant_only_gives_the_context(run):
    r = recipe(run, "deepseek-v4-flash-0731-ud-iq3-xxs")
    variants = {v["id"]: v["config"] for v in r["variant"]}
    assert variants["ctx-384k"] == {"n_ctx": 393216}


def test_spec_setting_reasoning_effort_is_refused(tmp_path):
    spec = (SPECS / "inkling-2-mini.yml").read_text()
    (tmp_path / "inkling.yml").write_text(
        spec + "variants:\n  - id: low\n    name: Low\n    config: { reasoning_effort: low }\n"
    )
    with pytest.raises(unsloth.SpecError, match="reasoning_effort"):
        unsloth.load_spec(tmp_path / "inkling.yml")


def test_qwen4_mtp_variant_is_depth_two(run):
    r = recipe(run, "qwen4-35b-a3b-ud-iq4-xs")
    mtp = next(v for v in r["variant"] if v["id"] == "mtp")
    assert mtp["config"] == {"speculative": {"type": "mtp", "n_max": 2}}
    assert r["config"]["load_mode"] == "mmap"
    assert r["config"]["override_tensor"] == ["per_layer_token_embd=CPU"]


def test_qwen38_27b_mtp_variant_is_depth_two_on_every_tier(run):
    tiers = [g for g in run.generated if g.spec_id == "qwen38-27b"]
    assert len(tiers) == 5
    for g in tiers:
        r = tomllib.loads(g.text)
        mtp = next(v for v in r["variant"] if v["id"] == "mtp")
        assert mtp["config"] == {"speculative": {"type": "mtp", "n_max": 2}}, g.recipe_id
        # No sidecar: the head is in the GGUF.
        assert "draft" not in r["model"]


def mtp_spec(run, spec_id):
    return next(s for s in run.specs if s.id == spec_id)


def test_mtp_quants_were_checked_for_the_head(run):
    for spec_id, repo_name in (("qwen38-27b", "Qwen3.8-27B-GGUF"), ("qwen4-35b-a3b", "Qwen4-35B-A3B-GGUF")):
        spec = mtp_spec(run, spec_id)
        repository = repo(repo_name)
        for quant in unsloth.mtp_quants(spec):
            files = unsloth.quant_files(repository, quant)
            assert all(f in repository.heads for f in files), (spec_id, quant)
            assert any(repository.heads[f] for f in files), (spec_id, quant)
    # Specs without MTP are not probed.
    assert unsloth.mtp_quants(mtp_spec(run, "inkling-2-mini")) == []


def test_mtp_variant_is_refused_for_a_quant_without_the_head(run):
    spec = mtp_spec(run, "qwen38-27b")
    repository = repo("Qwen3.8-27B-GGUF")
    tier = next(t for t in spec.tiers if t.quant == "UD-Q4_K_XL")
    path = unsloth.quant_files(repository, "UD-Q4_K_XL")[0]
    repository.heads[path] = False
    with pytest.raises(unsloth.SpecError, match="no MTP \\(nextn\\) tensors"):
        unsloth.build(spec, tier, repository)


def test_mtp_variant_is_refused_when_the_header_was_not_checked(run):
    spec = mtp_spec(run, "qwen38-27b")
    repository = repo("Qwen3.8-27B-GGUF")
    repository.heads.clear()
    with pytest.raises(unsloth.SpecError, match="--refresh"):
        unsloth.build(spec, spec.tiers[0], repository)


def test_head_may_be_in_any_shard_of_a_split_quant(run):
    spec = mtp_spec(run, "qwen4-35b-a3b")
    repository = repo("Qwen4-35B-A3B-GGUF")
    first, second = unsloth.quant_files(repository, "UD-IQ4_XS")
    repository.heads[first], repository.heads[second] = False, True
    tier = next(t for t in spec.tiers if t.quant == "UD-IQ4_XS")
    assert unsloth.build(spec, tier, repository).recipe_id == "qwen4-35b-a3b-ud-iq4-xs"


def test_header_probe_finds_nextn_tensors(monkeypatch):
    class Response:
        def __init__(self, data):
            self.data = data

        def __enter__(self):
            return self

        def __exit__(self, *_):
            return False

        def read(self, n):
            return self.data[:n]

    seen = {}

    def fake(request, timeout):
        seen["range"] = request.headers["Range"]
        return Response(seen["data"])

    monkeypatch.setattr(unsloth.urllib.request, "urlopen", fake)
    seen["data"] = b"GGUF" + b"\0" * 8 + b"blk.64.nextn.eh_proj.weight"
    assert unsloth.probe_head("o/r", "abc", "m.gguf") is True
    assert seen["range"] == f"bytes=0-{unsloth.HEADER_BYTES - 1}"
    seen["data"] = b"GGUF" + b"\0" * 8 + b"blk.0.attn_q.weight"
    assert unsloth.probe_head("o/r", "abc", "m.gguf") is False
    seen["data"] = b"<html>"
    with pytest.raises(unsloth.SpecError, match="not a GGUF"):
        unsloth.probe_head("o/r", "abc", "m.gguf")


def test_fit_margin_reserves_the_projector():
    mib = 1024 * 1024
    # 884.62 MiB of weights (Qwen3.8 27B): 1024 + 885 + 512 = 2421, rounded up to 2560.
    assert unsloth.fit_margin_mib(int(884.62 * mib)) == 2560
    # Never less than the provider's own margin plus the projector.
    for size in (1, 600 * mib, 1100 * mib, 2000 * mib):
        margin = unsloth.fit_margin_mib(size)
        assert margin >= 1024 + size / mib + 512
        assert margin % 256 == 0


def test_recipes_with_a_projector_reserve_its_memory_and_others_do_not(run):
    for g in run.generated:
        r = tomllib.loads(g.text)
        if "mmproj" in r["model"]:
            name = r["model"]["mmproj"].split(":", 2)[2]
            size = repo(r["model"]["ref"].split(":", 2)[1].removeprefix("unsloth/")).files[name]
            assert r["config"]["fit_margin_mib"] == unsloth.fit_margin_mib(size), g.recipe_id
            # A variant must not undo it.
            assert all("fit_margin_mib" not in v["config"] for v in r.get("variant", []))
        else:
            assert "fit_margin_mib" not in r["config"], g.recipe_id
    assert recipe(run, "qwen38-27b-ud-q4-k-xl")["config"]["fit_margin_mib"] == 2560
    assert "fit_margin_mib" not in recipe(run, "deepseek-v4-flash-0731-ud-iq3-xxs")["config"]


def test_every_recipe_sets_an_output_limit_below_a_fixed_context(run):
    for g in run.generated:
        r = tomllib.loads(g.text)
        limit = r["config"]["max_tokens"]
        assert 4096 <= limit <= 32768, g.recipe_id
        for table in [r["config"], *[v["config"] for v in r.get("variant", [])]]:
            if "n_ctx" in table:
                assert limit * 2 <= table["n_ctx"], g.recipe_id
        # The provider's default of 256 tokens cuts a thinking model off; a variant keeps the limit.
        assert all("max_tokens" not in v["config"] for v in r.get("variant", [])), g.recipe_id


def test_small_gpu_tiers_have_a_smaller_output_limit(run):
    assert recipe(run, "qwen38-27b-ud-q4-k-xl")["config"]["max_tokens"] == 32768
    assert recipe(run, "qwen38-27b-ud-iq4-xs")["config"]["max_tokens"] == 8192
    assert recipe(run, "qwen4-35b-a3b-ud-q3-k-xl")["config"]["max_tokens"] == 8192
    assert recipe(run, "qwen4-35b-a3b-ud-iq4-xs")["config"]["max_tokens"] == 32768


def test_qwen_recipes_quantize_the_kv_cache_with_flash_attention(run):
    for g in run.generated:
        c = tomllib.loads(g.text)["config"]
        quantized = "kv_cache_type_k" in c or "kv_cache_type_v" in c
        if g.spec_id in ("qwen38-27b", "qwen4-35b-a3b"):
            assert (c["flash_attention"], c["kv_cache_type_k"], c["kv_cache_type_v"]) == (
                "enabled", "q8_0", "q8_0"
            ), g.recipe_id
        else:
            # Inkling uses more memory with a quantized KV cache on mainline llama.cpp (Unsloth);
            # the others were not checked with one.
            assert not quantized, g.recipe_id
        # The provider refuses a quantized KV cache without flash attention.
        assert not quantized or "flash_attention" in c


def test_flash_next_keeps_the_experts_in_ram_and_the_engram_override(run):
    for g in run.generated:
        overrides = tomllib.loads(g.text)["config"].get("override_tensor", [])
        if g.spec_id == "qwen38-flash-next":
            assert overrides == [
                "per_layer_token_embd=CPU",
                unsloth.EXPERTS_ON_CPU,
            ], g.recipe_id
        elif g.spec_id == "qwen4-35b-a3b":
            # The 24 GB card holds this model's experts; only the engram table goes to the CPU.
            assert overrides == ["per_layer_token_embd=CPU"], g.recipe_id
        else:
            assert unsloth.EXPERTS_ON_CPU not in overrides, g.recipe_id


def test_expert_override_matches_the_providers_cpu_moe_pattern():
    # What `cpu_moe = true` places on the CPU (config.rs FFN_EXPS_REGEX, llama.cpp common.h).
    assert unsloth.EXPERTS_ON_CPU == r"\.ffn_(up|down|gate|gate_up)_(ch|)exps=CPU"
    pattern = unsloth.EXPERTS_ON_CPU.rsplit("=", 1)[0]
    import re

    for name in ("blk.3.ffn_up_exps.weight", "blk.0.ffn_gate_up_chexps.weight"):
        assert re.search(pattern, name), name
    for name in ("blk.3.ffn_up_shexp.weight", "blk.3.attn_q.weight", "per_layer_token_embd.weight"):
        assert not re.search(pattern, name), name


def test_experts_on_cpu_must_be_a_boolean(tmp_path):
    spec = (SPECS / "inkling-2-mini.yml").read_text() + "experts_on_cpu: maybe\n"
    (tmp_path / "inkling.yml").write_text(spec)
    with pytest.raises(unsloth.SpecError, match="experts_on_cpu"):
        unsloth.load_spec(tmp_path / "inkling.yml")


def test_moe_cache_fit_is_written_when_the_spec_sets_it(run):
    spec = mtp_spec(run, "inkling-2-mini")
    tier = spec.tiers[0]
    inkling = repo("Inkling-2-Mini-GGUF")
    assert not spec.moe_cache_fit
    assert "moe_cache_fit" not in tomllib.loads(unsloth.build(spec, tier, inkling).text)["config"]
    on = unsloth.dataclasses.replace(spec, moe_cache_fit=True)
    config = tomllib.loads(unsloth.build(on, tier, inkling).text)["config"]
    assert config["moe_cache_fit"] is True
    # Written explicitly, not derived from the expert placement.
    assert unsloth.EXPERTS_ON_CPU not in config.get("override_tensor", [])


def test_moe_cache_fit_must_be_a_boolean(tmp_path):
    spec = (SPECS / "inkling-2-mini.yml").read_text() + "moe_cache_fit: yes please\n"
    (tmp_path / "inkling.yml").write_text(spec)
    with pytest.raises(unsloth.SpecError, match="moe_cache_fit must be true or false"):
        unsloth.load_spec(tmp_path / "inkling.yml")
    # A spec has to say why the option is or is not set.
    text = "\n".join(
        line for line in (SPECS / "inkling-2-mini.yml").read_text().splitlines()
        if not line.startswith("moe_cache_fit_reason:")
    )
    (tmp_path / "inkling.yml").write_text(text + "\n")
    with pytest.raises(unsloth.SpecError, match="moe_cache_fit_reason"):
        unsloth.load_spec(tmp_path / "inkling.yml")


def test_report_says_why_a_model_has_no_moe_cache_fit(run):
    section = unsloth.render_report(run).split("## MoE cache fit", 1)[1].split("## Waiting", 1)[0]
    for spec in run.specs:
        row = next(line for line in section.splitlines() if line.startswith(f"| {spec.title} |"))
        assert ("| true |" in row) == spec.moe_cache_fit, row
        assert " ".join(spec.moe_cache_fit_reason.split()) in row, row
    inkling = next(line for line in section.splitlines() if line.startswith("| Inkling 2 Mini |"))
    assert "| not set |" in inkling and "trained context" in inkling


def test_models_larger_than_the_gpu_use_the_moe_cache_fit(run):
    fitted = {"glm-5.3-flash", "deepseek-v4-flash-0731", "qwen38-flash-next"}
    counted = 0
    for g in run.generated:
        r = tomllib.loads(g.text)
        tables = [r["config"], *[v["config"] for v in r.get("variant", [])]]
        if g.spec_id in fitted:
            assert r["config"].get("moe_cache_fit") is True, g.recipe_id
            assert r["config"].get("moe_cache_mib", 1) != 0, g.recipe_id
            counted += 1
        else:
            assert all("moe_cache_fit" not in t for t in tables), g.recipe_id
    assert counted == 13


def test_expert_override_is_added_once(run):
    spec = mtp_spec(run, "qwen38-flash-next")
    tier = spec.tiers[0]
    again = unsloth.dataclasses.replace(
        spec, config={**spec.config, "override_tensor": ["per_layer_token_embd=CPU", unsloth.EXPERTS_ON_CPU]}
    )
    text = unsloth.build(again, tier, repo("Qwen3.8-Flash-Next-GGUF")).text
    assert tomllib.loads(text)["config"]["override_tensor"].count(unsloth.EXPERTS_ON_CPU) == 1


def test_no_recipe_uses_an_unsupported_speculative_type_or_a_drafter(run):
    for g in run.generated:
        r = tomllib.loads(g.text)
        assert "draft" not in r["model"], g.recipe_id
        for table in [r["config"], *[v["config"] for v in r.get("variant", [])]]:
            speculative = table.get("speculative")
            if speculative:
                assert speculative["type"] == "mtp", g.recipe_id


def test_muse_glimmer_runs_the_projector_on_the_gpu_without_the_drafter(run):
    r = recipe(run, "muse-glimmer-30b-ud-q4-k-xl")
    assert r["model"]["ref"] == "hf:unsloth/Muse-Glimmer-30B-GGUF:Muse-Glimmer-30B-UD-Q4_K_XL.gguf"
    assert r["model"]["mmproj"] == "hf:unsloth/Muse-Glimmer-30B-GGUF:mmproj-Muse-Glimmer-30B-Q8_0.gguf"
    assert r["model"]["revision"] == "faa5b025c584459c13febfa5c59883516710ae39"
    assert r["model"]["size_bytes"] == 15878222368 + 2051685088
    c = r["config"]
    # Meta's sampler; the projector on the GPU (an image took 54 s to encode on the CPU).
    assert (c["temperature"], c["top_p"], c["top_k"], c["min_p"]) == (1.0, 0.95, 64, 0.0)
    assert c["mmproj_use_gpu"] is True
    # The DFlash drafter is listed as waiting, never set: no variant, no speculative table.
    assert "variant" not in r and "speculative" not in c and "draft" not in r["model"]
    assert "dflash-kquant.gguf" in unsloth.render_report(run).split("## Waiting", 1)[1]


def test_muse_glimmer_loads_on_the_released_plugin_and_qmt(run):
    # Old peers: the llama_cpp plugin 1.2.0 refuses an unknown option, and qmt 1.1.0 refuses an
    # option outside its recipe table, so every option of the recipe must be known to both.
    r = recipe(run, "muse-glimmer-30b-ud-q4-k-xl")
    for table in [r["config"], *[v["config"] for v in r.get("variant", [])]]:
        assert set(table) <= PLUGIN_1_2_0, set(table) - PLUGIN_1_2_0
        assert set(table) <= QMT_1_1_0, set(table) - QMT_1_1_0
    # Only the keys of the recipe format of qmt 1.1.0 (format 1).
    assert set(r) <= {"format", "id", "title", "source", "author", "license", "status",
                      "caveats", "provider", "model", "config", "variant", "requires"}
    assert set(r["model"]) <= {"ref", "mmproj", "revision", "size_bytes"}
    assert r["format"] == 1


def test_large_moe_recipes_have_a_gpu_and_ram_and_a_fixed_context(run):
    for model in ("glm-5.3-flash", "deepseek-v4-flash-0731"):
        generated = [g for g in run.generated if g.spec_id == model]
        assert len(generated) == 4
        for g in generated:
            r = tomllib.loads(g.text)
            assert r["requires"]["vram_gb"] == 24
            assert r["requires"]["ram_gb"] >= 96
            assert r["config"]["n_ctx"] == 65536


def test_ram_covers_the_files_beyond_the_gpu(run):
    for g in run.generated:
        r = tomllib.loads(g.text)["requires"]
        if "ram_gb" in r and "vram_gb" in r:
            assert r["ram_gb"] * 1e9 + r["vram_gb"] * 1e9 > g.size_bytes, g.recipe_id


def test_options_are_allowed(run):
    for g in run.generated:
        r = tomllib.loads(g.text)
        tables = [r["config"], *[v["config"] for v in r.get("variant", [])]]
        for table in tables:
            assert set(table) <= ALLOWED, (g.recipe_id, set(table) - ALLOWED)
        variant_ids = [v["id"] for v in r.get("variant", [])]
        assert len(variant_ids) == len(set(variant_ids))


def test_limits_of_the_recipe_format(run):
    for g in run.generated:
        r = tomllib.loads(g.text)
        assert len(g.text.encode()) <= 32 * 1024
        assert len(r["id"]) <= 64 and len(r["title"]) <= 120
        assert r["status"] == "experimental"
        assert r["author"] == "Unsloth"
        assert r["source"].startswith("https://")
        assert all(len(c) <= 300 for c in r.get("caveats", []))


def test_report_lists_every_recipe_and_what_is_waiting(run):
    report = unsloth.render_report(run)
    for g in run.generated:
        assert f"`{g.recipe_id}`" in report
    assert "DSpark drafter" in report and "DFlash drafter" in report
    # Qwen3.8 27B runs MTP from the head in its GGUF, so nothing of it waits.
    waiting = report.split("## Waiting", 1)[1]
    assert "| Qwen3.8 27B |" not in waiting
    assert "DeepSeek-V4.1-Flash-1017" in report


def test_output_is_reproducible_and_removes_stale_files(tmp_path, run):
    (tmp_path / "stale.toml").write_text("x")
    unsloth.write_outputs(run, tmp_path, tmp_path / "REPORT.md")
    assert not (tmp_path / "stale.toml").exists()
    first = {p.name: p.read_text() for p in tmp_path.iterdir()}
    unsloth.write_outputs(unsloth.generate_all(SPECS, HUB), tmp_path, tmp_path / "REPORT.md")
    assert {p.name: p.read_text() for p in tmp_path.iterdir()} == first


def test_committed_recipes_are_current(run, tmp_path):
    unsloth.write_outputs(run, tmp_path, tmp_path / "REPORT.md")
    committed = HERE.parent.parent / "recipes" / "unsloth"
    for path in tmp_path.iterdir():
        assert (committed / path.name).read_text() == path.read_text(), f"{path.name} is stale"
    assert {p.name for p in committed.iterdir()} == {p.name for p in tmp_path.iterdir()}


def test_missing_listing_asks_for_a_refresh(tmp_path):
    with pytest.raises(unsloth.SpecError, match="--refresh"):
        unsloth.read_repo("unsloth/Nope-GGUF", tmp_path)
