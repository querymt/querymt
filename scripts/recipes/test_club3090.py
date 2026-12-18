"""Tests of the club-3090 converter against the fixture tree in testdata/club3090."""

import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).parent))

import club3090  # noqa: E402

try:
    import tomllib
except ModuleNotFoundError:  # Python < 3.11
    tomllib = pytest.importorskip("tomli")

FIXTURE = Path(__file__).parent / "testdata" / "club3090"
COMMIT = "0123456789abcdef0123456789abcdef01234567"


@pytest.fixture(scope="module")
def checkout():
    return club3090.read_checkout(FIXTURE, commit=COMMIT)


@pytest.fixture(scope="module")
def conversion(checkout):
    return club3090.convert_all(checkout)


def recipe(conversion, slug):
    for c in conversion.converted:
        if c.slug == slug:
            return tomllib.loads(c.text)
    raise AssertionError(f"{slug} was not converted: {[s for s in conversion.skipped if s.slug == slug]}")


def skipped(conversion, slug):
    for s in conversion.skipped:
        if s.slug == slug:
            return s
    raise AssertionError(f"{slug} was not skipped")


def test_fixture_loads(checkout):
    assert len(checkout.registry) == 8
    entry = checkout.registry["llamacpp/demo-single-iq4xs"]
    assert entry["engine"] == "llama-cpp-local"
    command = club3090.read_command(checkout, entry)
    # `${VAR:-default}` takes the default, `${VAR:+...}` is dropped.
    assert command[command.index("-c") + 1] == "262144"
    assert "--image-min-tokens" not in command
    assert checkout.model("demo-27b")["weights"]["iq4xs"]["hf_repo"] == "example/Demo-27B-GGUF"


def test_provider_type_of_a_converted_recipe(conversion):
    assert conversion.converted
    for c in conversion.converted:
        r = tomllib.loads(c.text)
        # The provider type is the base, with no build and no pin.
        assert r["provider"] == {"factory": "llama_cpp"}, c.slug
        assert "provider" not in r["model"], c.slug


def test_mainline_llama_cpp_entry_is_converted(conversion):
    r = recipe(conversion, "llamacpp/demo-single-iq4xs")
    assert r["id"] == "demo-single-iq4xs"
    assert r["status"] == "experimental"
    assert r["provider"] == {"factory": "llama_cpp"}
    assert "provider" not in r["model"]
    assert r["model"]["ref"] == "hf:example/Demo-27B-GGUF:Demo-27B-UD-IQ4_XS.gguf"
    assert r["model"]["mmproj"] == "hf:example/Demo-27B-GGUF:mmproj-F16.gguf"
    assert r["model"]["revision"] == "4af51b3542f775b0a8e4b310bfb3f17e01c306c9"
    assert r["model"]["size_bytes"] == 15_280_000_000


def test_moe_cache_flags_are_mapped(conversion):
    r = recipe(conversion, "llamacpp/demo-moecache")
    config = r["config"]
    assert config["moe_cache_fit"] is True
    assert config["moe_cache_mib"] == 6144
    assert config["moe_cache_cpu_share"] == 0.25
    # `-cmoe` is the expert override, after the `-ot` entries: `cpu_moe` is not a recipe option.
    assert config["override_tensor"] == ["per_layer_token_embd=CPU", club3090.EXPERTS_ON_CPU]
    assert "cpu_moe" not in config
    converted = next(c for c in conversion.converted if c.slug == "llamacpp/demo-moecache")
    assert not any("moe" in flag for flag in converted.ignored), converted.ignored


def test_vllm_entry_is_not_converted(conversion):
    s = skipped(conversion, "vllm/demo-awq")
    assert "engine not supported" in s.reason
    assert not any(c.slug == "vllm/demo-awq" for c in conversion.converted)
    assert "| `vllm/demo-awq` | engine not supported" in club3090.render_report(conversion)


def test_deprecated_entry_is_not_converted(conversion):
    s = skipped(conversion, "llamacpp/demo-old")
    assert s.reason == "status deprecated"
    assert "| `llamacpp/demo-old` | status deprecated |" in club3090.render_report(conversion)


def test_origin_of_a_converted_recipe(conversion):
    r = recipe(conversion, "llamacpp/demo-single-iq4xs")
    assert r["source"] == (
        "https://github.com/noonghunna/club-3090/blob/" + COMMIT
        + "/models/demo-27b/llama-cpp/compose/single/iq4xs/q4kv-vision.yml"
    )
    assert r["license"] == "Apache-2.0"
    assert r["author"] == "club-3090 contributors"


def test_caveats_are_carried_over(conversion):
    r = recipe(conversion, "llamacpp/demo-caveats")
    assert r["status"] == "caveats"
    assert r["caveats"] == [
        "Vision is untested beyond one image; long prompts may run out of memory."
    ]


def test_options_of_a_single_card_entry(conversion):
    config = recipe(conversion, "llamacpp/demo-single-iq4xs")["config"]
    assert config["n_ctx"] == 262144
    assert config["n_ubatch"] == 512
    assert config["flash_attention"] == "enabled"
    assert config["kv_cache_type_k"] == "q4_0"
    assert config["kv_cache_type_v"] == "q4_0"
    assert config["speculative"] == {"type": "mtp", "n_max": 2}
    # Serving options are left out.
    for key in ("port", "host", "alias", "np", "parallel"):
        assert key not in config
    assert "n_gpu_layers" not in config


def test_requirements_of_a_dual_card_entry(conversion):
    r = recipe(conversion, "llamacpp/demo-dual-q8")
    assert r["requires"] == {"gpus": 2, "vram_gb": 24}
    single = recipe(conversion, "llamacpp/demo-single-iq4xs")
    assert single["requires"] == {"gpus": 1, "vram_gb": 24}
    # Flags with no recipe equivalent that only place the model are left out, not converted.
    assert "split" not in r["config"] and "tensor_split" not in r["config"]
    assert r["config"]["penalty_last_n"] == 256
    assert r["config"]["repeat_penalty"] == 1.1


def test_thinking_by_default(conversion):
    r = recipe(conversion, "llamacpp/demo-single-iq4xs")
    assert r["config"]["temperature"] == 1.0
    assert r["config"]["top_p"] == 0.95
    (variant,) = r["variant"]
    assert variant["id"] == "instruct"
    assert variant["name"] == "No thinking"
    assert variant["config"]["temperature"] == 0.7
    assert variant["config"]["top_p"] == 0.8
    assert variant["config"]["presence_penalty"] == 1.5
    assert variant["config"]["enable_thinking"] is False


def test_option_without_a_counterpart(conversion):
    s = skipped(conversion, "llamacpp/demo-unmapped")
    assert "--override-kv" in s.reason
    assert "--override-kv" in club3090.render_report(conversion)
    assert not any(c.slug == "llamacpp/demo-unmapped" for c in conversion.converted)


def test_patched_chat_template(conversion):
    r = recipe(conversion, "llamacpp/demo-patched")
    assert r["status"] == "experimental"
    assert any("chat template" in c and "QueryMT uses the model's own template" in c for c in r["caveats"])


def test_long_status_notes_are_cut_to_the_caveat_limit():
    text = "word " * 200
    cut = club3090.cut(text)
    assert len(cut) <= club3090.CAVEAT_MAX and cut.endswith("…")


def test_output_is_written_and_stale_files_are_removed(tmp_path, conversion):
    out = tmp_path / "club-3090"
    out.mkdir()
    (out / "stale.toml").write_text("x")
    report = tmp_path / "REPORT.md"
    club3090.write_outputs(conversion, out, report)
    names = sorted(p.name for p in out.glob("*.toml"))
    assert names == [
        "demo-caveats.toml",
        "demo-dual-q8.toml",
        "demo-moecache.toml",
        "demo-patched.toml",
        "demo-single-iq4xs.toml",
    ]
    assert "Skipped" in report.read_text()
    for name in names:
        tomllib.loads((out / name).read_text())


def test_compose_defaults_without_a_colon_are_resolved():
    assert club3090.substitute("--a ${KV-q4_0} --b ${N:-2}${X:+y}") == "--a q4_0 --b 2"


def test_unresolved_variable_skips_the_entry(tmp_path):
    compose = tmp_path / "c.yml"
    compose.write_text("services:\n  s:\n    command: --cache-type-k ${KV:?set it}\n")
    checkout = club3090.Checkout(root=tmp_path, commit=COMMIT, registry={}, models={})
    with pytest.raises(ValueError):
        club3090.read_command(checkout, {"compose_path": "c.yml"})


def test_skip_reasons_stay_in_one_table_cell():
    conversion = club3090.Conversion(
        COMMIT, [], [club3090.Skipped("x", "bad | value\nsecond line")]
    )
    assert "| `x` | bad \\| value second line |" in club3090.render_report(conversion)
