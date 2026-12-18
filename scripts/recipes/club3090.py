#!/usr/bin/env python3
"""Convert club-3090 llama.cpp catalog entries into QueryMT model recipes.

Usage:
    python3 scripts/recipes/club3090.py <club-3090 checkout> \
        --out recipes/club-3090 --report recipes/club-3090/REPORT.md

Needs PyYAML (`uv run --with pyyaml scripts/recipes/club3090.py ...`).

club-3090 (https://github.com/noonghunna/club-3090, Apache-2.0) describes every runnable setup
as a registry entry plus one docker compose file. This script reads those and writes one recipe
(TOML, see docs/docs/core/recipes.md) per entry that runs on MAINLINE llama.cpp. It is a
maintenance script, run by hand when club-3090 changes; its output is reviewed like any other
change. Design D10 of the `add-model-recipes` change.

FIELD MAPPING
=============

Which entries are converted
---------------------------
| registry key                  | rule                                                         |
|-------------------------------|--------------------------------------------------------------|
| slug prefix + `engine`        | slug starts with `llamacpp/` and `engine = llama-cpp-local`  |
|                               | (mainline llama.cpp). Anything else: "engine not supported" |
|                               | (vLLM, SGLang, ik-llama, club-3090's own llama.cpp builds,   |
|                               | ExLlamaV3, custom engines).                                  |
| `status`                      | `production`, `caveats`, `experimental` are converted;       |
|                               | `incubating`, `preview`, `upstream-gated`, `deprecated` are  |
|                               | skipped with the status as the reason.                       |

Recipe document, from the registry entry
----------------------------------------
| registry key                  | recipe field                                                 |
|-------------------------------|--------------------------------------------------------------|
| slug (`llamacpp/<id>`)        | `id` = `<id>`                                                |
| model profile `display_name`, | `title` = `<display_name> <weights_variant> on <tp> GPU(s)`  |
|   `weights_variant`, `tp`     |                                                              |
| `compose_path`                | `source` = URL of that file in the club-3090 repository      |
|                               | (pinned to the converted commit)                             |
| (fixed)                       | `author = "club-3090 contributors"`, `license = "Apache-2.0"`|
| `status`                      | production -> `production`; caveats -> `caveats`;            |
|                               | experimental -> `experimental`                               |
| `status_note` (status caveats)| one entry of `caveats`, cut to 300 characters                |
| `tp`                          | `requires.gpus`; `requires.vram_gb = 24` (club-3090 targets  |
|                               | 24 GB cards)                                                 |
| `host_ram_gb`                 | `requires.ram_gb` when set                                   |
| `sampler_profiles` +          | the default row -> `[config]` (temperature, top_p, top_k,    |
|   `sampler_default_mode`      | min_p, presence_penalty, repetition_penalty -> repeat_penalty);|
|                               | the other row -> `[[variant]]` `instruct` ("No thinking",    |
|                               | `enable_thinking = false`) or `thinking` ("Thinking",        |
|                               | `enable_thinking = true`)                                    |

Weights, from the model profile (`scripts/lib/profiles/models/<model>.yml`, `weights:`)
----------------------------------------------------------------------------------------
| weights key                   | recipe field                                                 |
|-------------------------------|--------------------------------------------------------------|
| `hf_repo` + `files[0]`        | `model.ref = hf:<hf_repo>:<files[0]>`                        |
| further `files` of a split    | not listed (the provider finds the other parts)              |
|   model (`-0000N-of-0000M`)   |                                                              |
| a `files` entry named mmproj  | `model.mmproj`                                               |
| any other further `files`     | `model.shards`                                               |
| `revision`                    | `model.revision`                                             |
| `size_gb`                     | `model.size_bytes` (decimal GB, plus the projector's)        |
| `weights_companions` of kind  | `model.mmproj = hf:<companion hf_repo>:<companion files[0]>` |
|   `mmproj`                    |                                                              |
| companions of kind `draft`    | `model.draft` (only with a speculative type QueryMT has)     |

llama-server flags of the entry's compose `command:` (`${VAR:-default}` takes the default)
-----------------------------------------------------------------------------------------
| flag                                   | recipe option                                  |
|----------------------------------------|------------------------------------------------|
| `-c`, `--ctx-size`                     | `n_ctx`                                        |
| `-b`, `--batch-size`                   | `n_batch`                                      |
| `-ub`, `--ubatch-size`                 | `n_ubatch`                                     |
| `-fa`, `--flash-attn on/off/auto`      | `flash_attention` enabled/disabled/auto        |
| `-ctk`, `--cache-type-k`               | `kv_cache_type_k`                              |
| `-ctv`, `--cache-type-v`               | `kv_cache_type_v`                              |
| `--swa-full`                           | `swa_full = true`                              |
| `-ngl`, `--n-gpu-layers N`             | `n_gpu_layers` (99 / all: left out, the default)|
| `--fit on/off`                         | `fit`                                          |
| `--load-mode M`                        | `load_mode`                                    |
| `--lazy-mode M`                        | `lazy_mode`                                    |
| `-ot`, `--override-tensor A=B,C=D`     | `override_tensor = ["A=B", "C=D"]`             |
| `-mmdev none`, `--no-mmproj-offload`   | `mmproj_use_gpu = false`                       |
| `--moe-cache-fit`                      | `moe_cache_fit = true`                         |
| `--moe-cache-mib N`                    | `moe_cache_mib`                                |
| `--moe-cache-cpu-share F`              | `moe_cache_cpu_share`                          |
| `-cmoe`, `--cpu-moe`                   | an `override_tensor` entry for the expert      |
|                                        | tensors (`EXPERTS_ON_CPU`), after the `-ot`    |
|                                        | entries: `cpu_moe` is not a recipe option      |
| `--spec-type draft-mtp`                | `speculative.type = "mtp"`                     |
| `--spec-draft-n-max / -n-min / -p-min` | `speculative.n_max / n_min / p_min`            |
| `--temp`, `--top-p`, `--top-k`,        | `temperature`, `top_p`, `top_k`, `min_p`,      |
|   `--min-p`, `--repeat-penalty`,       | `repeat_penalty`, `presence_penalty`           |
|   `--presence-penalty`                 | (the sampler rows of the registry win)         |
| `--repeat-last-n`                      | `penalty_last_n`                               |
| `--reasoning on/off/true/false`        | `enable_thinking`                              |
| `--reasoning-budget N` (N > 0)         | `thinking_budget`                              |
| `--chat-template-file`                 | not mapped: the entry becomes `experimental`   |
|                                        | with a caveat (QueryMT uses the model's own    |
|                                        | template)                                      |

Ignored serving flags (do not change what the model computes, or are the provider's own job):
`--host --port --alias -np/--parallel --jinja --reasoning-format --reasoning-budget-message
--reasoning-preserve --cache-prompt --no-webui --metrics --cont-batching --no-warmup --slots
--timeout --api-key --log-*`, device placement (`-sm/--split-mode`, `-ts/--tensor-split`,
`-mg/--main-gpu`, `--device`) and thread counts (`-t`, `-tb`) which a recipe may not set, and
`-m` / `--mmproj` / `-md` (the files come from the weights, above).

Any other flag has no QueryMT counterpart: the entry is NOT converted and the report names the
flag. The same goes for a `--spec-type` QueryMT does not run (only `draft-mtp`).

The sampler flags that the entrypoint script of a compose file sets (the `ROW=(...)` array) are
not read; the registry's `sampler_profiles` carry the same rows.
"""

from __future__ import annotations

import argparse
import dataclasses
import json
import re
import shlex
import subprocess
import sys
from pathlib import Path

import yaml

REPO_URL = "https://github.com/noonghunna/club-3090"
AUTHOR = "club-3090 contributors"
LICENSE = "Apache-2.0"
VRAM_GB = 24
CAVEAT_MAX = 300
CONVERTED_STATUSES = {"production": "production", "caveats": "caveats", "experimental": "experimental"}

# ---- flags ------------------------------------------------------------------------------

# flag -> (recipe key, kind)
INT, STR, FLOAT = "int", "str", "float"
OPTION_FLAGS = {
    "-c": ("n_ctx", INT),
    "--ctx-size": ("n_ctx", INT),
    "-b": ("n_batch", INT),
    "--batch-size": ("n_batch", INT),
    "-ub": ("n_ubatch", INT),
    "--ubatch-size": ("n_ubatch", INT),
    "-ctk": ("kv_cache_type_k", STR),
    "--cache-type-k": ("kv_cache_type_k", STR),
    "-ctv": ("kv_cache_type_v", STR),
    "--cache-type-v": ("kv_cache_type_v", STR),
    "--top-k": ("top_k", INT),
    "--top-p": ("top_p", FLOAT),
    "--min-p": ("min_p", FLOAT),
    "--temp": ("temperature", FLOAT),
    "--temperature": ("temperature", FLOAT),
    "--repeat-penalty": ("repeat_penalty", FLOAT),
    "--presence-penalty": ("presence_penalty", FLOAT),
    "--frequency-penalty": ("frequency_penalty", FLOAT),
    "--repeat-last-n": ("penalty_last_n", INT),
    "--load-mode": ("load_mode", STR),
    "--lazy-mode": ("lazy_mode", STR),
    "--moe-cache-mib": ("moe_cache_mib", INT),
    "--moe-cache-cpu-share": ("moe_cache_cpu_share", FLOAT),
}
# What `cpu_moe = true` (llama.cpp `-cmoe`) adds to the tensor overrides: llama.cpp's
# LLM_FFN_EXPS_REGEX, FFN_EXPS_REGEX in crates/providers/llama-cpp/src/config.rs. A recipe sets it
# as an `override_tensor` entry, which clients accept without knowing `cpu_moe`.
EXPERTS_ON_CPU = r"\.ffn_(up|down|gate|gate_up)_(ch|)exps=CPU"
FLASH = {"on": "enabled", "off": "disabled", "auto": "auto"}
BOOL = {"on": True, "true": True, "1": True, "off": False, "false": False, "0": False}

# flag -> number of arguments it takes (None-valued flags take 0)
IGNORED_FLAGS = {
    "--host": 1, "--port": 1, "--alias": 1, "-np": 1, "--parallel": 1, "--jinja": 0,
    "--reasoning-format": 1, "--reasoning-budget-message": 1, "--reasoning-preserve": 0,
    "--no-reasoning-preserve": 0, "--cache-prompt": 0, "--no-webui": 0, "--metrics": 0,
    "--cont-batching": 0, "-cb": 0, "--no-warmup": 0, "--slots": 0, "--timeout": 1, "-to": 1,
    "--api-key": 1, "-sm": 1, "--split-mode": 1, "-ts": 1, "--tensor-split": 1, "-mg": 1,
    "--main-gpu": 1, "--device": 1, "-dev": 1, "-t": 1, "--threads": 1, "-tb": 1,
    "--threads-batch": 1, "--log-disable": 0, "--log-file": 1, "--log-prefix": 0,
    "--log-timestamps": 0, "--no-mmap": 0, "-m": 1, "--model": 1, "--mmproj": 1, "-md": 1,
    "--model-draft": 1, "--spec-draft-model": 1,
}
# Ignored flags every entry has: not worth a line in the report.
QUIET_FLAGS = {
    "--host", "--port", "--alias", "-np", "--parallel", "--jinja", "--reasoning-format",
    "-m", "--model", "--mmproj", "-md", "--model-draft", "--spec-draft-model", "--cache-prompt",
}
SPEC_FLAGS = {"--spec-draft-n-max": "n_max", "--spec-draft-n-min": "n_min", "--spec-draft-p-min": "p_min"}


# ---- reading a checkout -----------------------------------------------------------------


@dataclasses.dataclass
class Checkout:
    root: Path
    commit: str
    registry: dict  # slug -> entry
    models: dict  # model id -> model profile

    def model(self, model_id: str) -> dict:
        if model_id not in self.models:
            path = self.root / "scripts/lib/profiles/models" / f"{model_id}.yml"
            self.models[model_id] = yaml.safe_load(path.read_text()) if path.exists() else {}
        return self.models[model_id]


def read_checkout(root: Path, commit: str | None = None) -> Checkout:
    root = Path(root)
    registry_path = root / "scripts/lib/profiles/registry.yaml"
    registry = yaml.safe_load(registry_path.read_text())
    entries = registry.get("entries") or {}
    if commit is None:
        try:
            commit = subprocess.run(
                ["git", "-C", str(root), "rev-parse", "HEAD"],
                capture_output=True, text=True, check=True,
            ).stdout.strip()
        except (OSError, subprocess.CalledProcessError) as error:
            # `source` URLs must name a fixed commit, never a moving branch.
            raise SystemExit(
                f"cannot read the commit of {root} ({error}); pass it with --commit"
            ) from error
    return Checkout(root=root, commit=commit, registry=entries, models={})


_SUBST_DEFAULT = re.compile(r"\$\{[A-Za-z_][A-Za-z0-9_]*:?-([^${}]*)\}")
_UNRESOLVED = re.compile(r"\$\{|\$[A-Za-z_]")
_SUBST_ALT = re.compile(r"\$\{[A-Za-z_][A-Za-z0-9_]*:\+[^${}]*\}")
_SUBST_PLAIN = re.compile(r"\$\{[A-Za-z_][A-Za-z0-9_]*\}")


def substitute(text: str) -> str:
    """Resolve `${VAR:-default}` and `${VAR-default}` to the default and drop `${VAR:+...}`
    and `${VAR}`. Any other interpolation is left in place for `read_command` to refuse."""
    previous = None
    while previous != text:
        previous = text
        text = _SUBST_DEFAULT.sub(r"\1", text)
        text = _SUBST_ALT.sub("", text)
        text = _SUBST_PLAIN.sub("", text)
    return text


def read_command(checkout: Checkout, entry: dict) -> list[str]:
    """The llama-server arguments of the entry's compose file."""
    path = checkout.root / entry["compose_path"]
    compose = yaml.safe_load(path.read_text())
    service = next(iter(compose["services"].values()))
    command = service.get("command") or ""
    if isinstance(command, list):
        command = " ".join(str(part) for part in command)
    command = substitute(command)
    unresolved = _UNRESOLVED.search(command)
    if unresolved:
        raise ValueError(f"unresolved variable at `{command[unresolved.start():][:40]}`")
    return shlex.split(command)


# ---- conversion -------------------------------------------------------------------------


@dataclasses.dataclass
class Skipped:
    slug: str
    reason: str


@dataclasses.dataclass
class Converted:
    slug: str
    recipe_id: str
    status: str
    text: str
    ignored: list[str]


def number(text: str, kind: str):
    """The flag value as a number, or None when it is not one (reported as unmapped)."""
    if kind == INT:
        return int(float(text)) if re.fullmatch(r"-?\d+(\.0+)?", text) else None
    try:
        return float(text)
    except ValueError:
        return None


def is_mainline(slug: str, entry: dict) -> bool:
    return slug.startswith("llamacpp/") and entry.get("engine") == "llama-cpp-local"


def parse_flags(tokens: list[str]):
    """Map llama-server arguments to (config, speculative, flags, unmapped, ignored)."""
    config: dict = {}
    spec: dict = {}
    unmapped: list[str] = []
    ignored: list[str] = []
    patched_template = False
    spec_type = None
    experts_on_cpu = False
    i = 0
    while i < len(tokens):
        flag = tokens[i]
        value = tokens[i + 1] if i + 1 < len(tokens) else None

        def take_value():
            nonlocal i
            i += 2
            return value

        if flag in OPTION_FLAGS and value is not None:
            key, kind = OPTION_FLAGS[flag]
            parsed = value if kind == STR else number(value, kind)
            if parsed is None:
                unmapped.append(f"{flag} {value}")
            else:
                config[key] = parsed
            take_value()
        elif flag in ("-fa", "--flash-attn") and value is not None:
            if value in FLASH:
                config["flash_attention"] = FLASH[value]
            else:
                unmapped.append(f"{flag} {value}")
            take_value()
        elif flag == "--swa-full":
            config["swa_full"] = True
            i += 1
        elif flag == "--moe-cache-fit":
            config["moe_cache_fit"] = True
            i += 1
        elif flag in ("-cmoe", "--cpu-moe"):
            experts_on_cpu = True
            i += 1
        elif flag in ("-ngl", "--n-gpu-layers") and value is not None:
            if value not in ("99", "all", "999"):
                config["n_gpu_layers"] = int(value) if value.isdigit() else None
                if config["n_gpu_layers"] is None:
                    del config["n_gpu_layers"]
                    unmapped.append(f"{flag} {value}")
            take_value()
        elif flag == "--fit" and value is not None:
            if value in BOOL:
                config["fit"] = BOOL[value]
            else:
                unmapped.append(f"{flag} {value}")
            take_value()
        elif flag in ("-ot", "--override-tensor") and value is not None:
            config["override_tensor"] = [part for part in value.split(",") if part]
            take_value()
        elif flag == "-mmdev" and value is not None:
            if value == "none":
                config["mmproj_use_gpu"] = False
            else:
                unmapped.append(f"{flag} {value}")
            take_value()
        elif flag == "--no-mmproj-offload":
            config["mmproj_use_gpu"] = False
            i += 1
        elif flag == "--spec-type" and value is not None:
            spec_type = value
            take_value()
        elif flag in SPEC_FLAGS and value is not None:
            key = SPEC_FLAGS[flag]
            parsed = number(value, FLOAT if key == "p_min" else INT)
            if parsed is None:
                unmapped.append(f"{flag} {value}")
            else:
                spec[key] = parsed
            take_value()
        elif flag == "--reasoning" and value is not None:
            if value in BOOL:
                config["enable_thinking"] = BOOL[value]
            else:
                unmapped.append(f"{flag} {value}")
            take_value()
        elif flag == "--reasoning-budget" and value is not None:
            if value.lstrip("-").isdigit() and int(value) > 0:
                config["thinking_budget"] = int(value)
            else:
                ignored.append(f"{flag} {value}")
            take_value()
        elif flag == "--chat-template-file" and value is not None:
            patched_template = True
            take_value()
        elif flag in IGNORED_FLAGS:
            width = IGNORED_FLAGS[flag]
            if flag not in QUIET_FLAGS:
                ignored.append(flag if width == 0 else f"{flag} {value}")
            i += 1 + width
        elif flag.startswith("-"):
            unmapped.append(flag if value is None or value.startswith("-") else f"{flag} {value}")
            i += 1
        else:
            i += 1  # a stray value
    if experts_on_cpu:
        # Placed after the `-ot` entries, as llama.cpp and the provider do: the first match wins.
        overrides = config.setdefault("override_tensor", [])
        if EXPERTS_ON_CPU not in overrides:
            overrides.append(EXPERTS_ON_CPU)
    if spec_type is not None:
        if spec_type == "draft-mtp":
            spec["type"] = "mtp"
        else:
            unmapped.append(f"--spec-type {spec_type}")
    return config, spec, unmapped, ignored, patched_template


SAMPLER_KEYS = {
    "temperature": "temperature",
    "top_p": "top_p",
    "top_k": "top_k",
    "min_p": "min_p",
    "presence_penalty": "presence_penalty",
    "repetition_penalty": "repeat_penalty",
}


def sampler_row(row: dict) -> dict:
    out = {}
    for key, target in SAMPLER_KEYS.items():
        if key in row and row[key] is not None:
            out[target] = row[key]
    return out


def cut(text: str, limit: int = CAVEAT_MAX) -> str:
    text = " ".join(str(text).split())
    if len(text) <= limit:
        return text
    cutoff = text[: limit - 1]
    space = cutoff.rfind(" ")
    if space > limit // 2:
        cutoff = cutoff[:space]
    return cutoff.rstrip(" ,;:.") + "…"


def is_split_part(path: str, first: str) -> bool:
    return bool(re.search(r"-\d{5}-of-\d{5}\.gguf$", path)) and bool(
        re.search(r"-\d{5}-of-\d{5}\.gguf$", first)
    )


def hf(repo: str, path: str) -> str:
    return f"hf:{repo}:{path}"


def weights_of(checkout: Checkout, entry: dict):
    """(model ref, mmproj ref, shards, draft ref, revision, size bytes) or an error string."""
    profile = checkout.model(entry["model"])
    weights = (profile.get("weights") or {}).get(entry["weights_variant"])
    if not weights or not weights.get("hf_repo") or not weights.get("files"):
        return f"weights `{entry['weights_variant']}` have no Hugging Face repository or files"
    repo = weights["hf_repo"]
    files = list(weights["files"])
    model_ref = hf(repo, files[0])
    mmproj = None
    shards: list[str] = []
    for extra in files[1:]:
        if is_split_part(extra, files[0]):
            continue
        if "mmproj" in extra.lower():
            mmproj = hf(repo, extra)
        else:
            shards.append(hf(repo, extra))
    revision = weights.get("revision")
    size_gb = float(weights.get("size_gb") or 0)
    draft = None
    for name in entry.get("weights_companions") or []:
        companion = (profile.get("weights") or {}).get(name)
        if not companion or not companion.get("files") or not companion.get("hf_repo"):
            return f"companion weights `{name}` are not on Hugging Face"
        ref = hf(companion["hf_repo"], companion["files"][0])
        kind = companion.get("kind")
        if kind == "mmproj":
            mmproj = ref
        elif kind == "draft":
            draft = ref
        else:
            return f"companion weights `{name}` have the unknown kind `{kind}`"
        if companion.get("revision") and companion.get("revision") != revision:
            if companion["hf_repo"] == repo:
                return f"companion `{name}` is pinned to another revision than the model"
        if kind == "mmproj":
            size_gb += float(companion.get("size_gb") or 0)
    size_bytes = int(round(size_gb * 1e9)) if size_gb > 0 else None
    return model_ref, mmproj, shards, draft, revision, size_bytes


def convert_entry(checkout: Checkout, slug: str, entry: dict):
    """A `Converted` recipe, or a `Skipped` with the reason."""
    if not is_mainline(slug, entry):
        return Skipped(slug, f"engine not supported ({entry.get('engine')})")
    status = entry.get("status")
    if status not in CONVERTED_STATUSES:
        return Skipped(slug, f"status {status}")
    try:
        tokens = read_command(checkout, entry)
    except (
        OSError, KeyError, StopIteration, ValueError, TypeError, AttributeError, yaml.YAMLError,
    ) as error:
        return Skipped(slug, f"compose file cannot be read ({error})")
    config, spec, unmapped, ignored, patched = parse_flags(tokens)
    if unmapped:
        shown = ", ".join(f"`{u}`" for u in unmapped)
        return Skipped(slug, f"option without a QueryMT counterpart: {shown}")
    try:
        found = weights_of(checkout, entry)
    except (OSError, yaml.YAMLError) as error:
        return Skipped(slug, f"model profile cannot be read ({error})")
    if isinstance(found, str):
        return Skipped(slug, found)
    model_ref, mmproj, shards, draft, revision, size_bytes = found
    if draft is not None and "type" not in spec:
        draft = None
    if spec:
        config["speculative"] = spec

    caveats: list[str] = []
    out_status = CONVERTED_STATUSES[status]
    if status == "caveats":
        note = entry.get("status_note")
        caveats.append(cut(note) if note else "club-3090 lists this entry with caveats; see the source.")
    if patched:
        out_status = "experimental"
        caveats.append(
            "club-3090 runs this model with a patched chat template; QueryMT uses the model's own template."
        )

    variants = []
    profiles = entry.get("sampler_profiles") or {}
    if profiles:
        default_mode = entry.get("sampler_default_mode") or ("thinking" if "thinking" in profiles else next(iter(profiles)))
        for key, value in sampler_row(profiles.get(default_mode, {})).items():
            config[key] = value
        for mode, row in profiles.items():
            if mode == default_mode:
                continue
            if mode not in ("instruct", "thinking"):
                continue
            options = sampler_row(row)
            options["enable_thinking"] = mode == "thinking"
            variants.append(
                {
                    "id": mode,
                    "name": "No thinking" if mode == "instruct" else "Thinking",
                    "config": options,
                }
            )

    profile = checkout.model(entry["model"])
    # Display names can carry a long parenthesis of architecture notes; the title keeps the name.
    display = (profile.get("display_name") or entry["model"]).split(" (")[0]
    tp = int(entry.get("tp") or 1)
    recipe_id = slug.split("/", 1)[1]
    recipe = {
        "id": recipe_id,
        "title": cut(f"{display} {entry['weights_variant']} on {tp} GPU{'s' if tp != 1 else ''}", 120),
        "source": f"{REPO_URL}/blob/{checkout.commit}/{entry['compose_path']}",
        "author": AUTHOR,
        "license": LICENSE,
        "status": out_status,
        "caveats": caveats,
        "provider": {"factory": "llama_cpp"},
        "model": {
            "ref": model_ref,
            "mmproj": mmproj,
            "shards": shards,
            "draft": draft,
            "revision": revision,
            "size_bytes": size_bytes,
        },
        "config": config,
        "variants": variants,
        "requires": {"gpus": tp, "vram_gb": VRAM_GB, "ram_gb": entry.get("host_ram_gb")},
    }
    return Converted(slug, recipe_id, out_status, render_recipe(recipe), ignored)


# ---- TOML output ------------------------------------------------------------------------


def toml_value(value) -> str:
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, int):
        return str(value)
    if isinstance(value, float):
        return repr(value)
    if isinstance(value, str):
        return json.dumps(value, ensure_ascii=False)
    if isinstance(value, list):
        return "[" + ", ".join(toml_value(v) for v in value) + "]"
    if isinstance(value, dict):
        return "{ " + ", ".join(f"{k} = {toml_value(v)}" for k, v in value.items()) + " }"
    raise TypeError(f"cannot write {value!r} as TOML")


def toml_lines(table: dict) -> list[str]:
    return [f"{key} = {toml_value(value)}" for key, value in table.items() if value not in (None, [])]


def render_recipe(recipe: dict) -> str:
    lines = [
        "# Converted from club-3090 (https://github.com/noonghunna/club-3090, Apache-2.0)",
        "# by scripts/recipes/club3090.py. Do not edit by hand; re-run the converter.",
        "format = 1",
    ]
    for key in ("id", "title", "source", "author", "license", "status", "caveats"):
        value = recipe[key]
        if value not in (None, []):
            lines.append(f"{key} = {toml_value(value)}")
    model = recipe["model"]
    lines += ["", "[provider]", f'factory = {toml_value(recipe["provider"]["factory"])}']
    lines += ["", "[model]", f'ref = {toml_value(model["ref"])}']
    for key in ("mmproj", "shards", "draft", "revision", "size_bytes"):
        if model.get(key) not in (None, []):
            lines.append(f"{key} = {toml_value(model[key])}")
    if recipe["config"]:
        lines += ["", "[config]"] + toml_lines(recipe["config"])
    for variant in recipe["variants"]:
        lines += ["", "[[variant]]", f'id = {toml_value(variant["id"])}', f'name = {toml_value(variant["name"])}']
        lines += ["", "[variant.config]"] + toml_lines(variant["config"])
    requires = recipe["requires"]
    lines += ["", "[requires]"] + toml_lines(requires)
    return "\n".join(lines) + "\n"


# ---- running ----------------------------------------------------------------------------


@dataclasses.dataclass
class Conversion:
    commit: str
    converted: list[Converted]
    skipped: list[Skipped]


def convert_all(checkout: Checkout) -> Conversion:
    converted, skipped = [], []
    for slug, entry in checkout.registry.items():
        result = convert_entry(checkout, slug, entry)
        (converted if isinstance(result, Converted) else skipped).append(result)
    ids = [c.recipe_id for c in converted]
    for duplicate in {i for i in ids if ids.count(i) > 1}:
        raise SystemExit(f"two entries convert to the id `{duplicate}`")
    return Conversion(checkout.commit, converted, skipped)


def render_report(conversion: Conversion) -> str:
    lines = [
        "# club-3090 conversion report",
        "",
        f"Converted from https://github.com/noonghunna/club-3090 at commit `{conversion.commit}`",
        "by `scripts/recipes/club3090.py` (Apache-2.0; see `recipes/NOTICE`).",
        "",
        f"- Converted: {len(conversion.converted)}",
        f"- Skipped: {len(conversion.skipped)}",
        "",
        "## Converted",
        "",
        "| Recipe | Entry | Status | Serving flags left out |",
        "|--------|-------|--------|------------------------|",
    ]
    for c in sorted(conversion.converted, key=lambda c: c.recipe_id):
        left_out = ", ".join(f"`{f}`" for f in c.ignored) or "-"
        lines.append(f"| `{c.recipe_id}` | `{c.slug}` | {c.status} | {left_out} |")
    lines += ["", "## Skipped", "", "| Entry | Reason |", "|-------|--------|"]
    for s in sorted(conversion.skipped, key=lambda s: s.slug):
        reason = " ".join(s.reason.split()).replace("|", "\\|")
        lines.append(f"| `{s.slug}` | {reason} |")
    return "\n".join(lines) + "\n"


def write_outputs(conversion: Conversion, out: Path, report: Path | None) -> None:
    out.mkdir(parents=True, exist_ok=True)
    wanted = {f"{c.recipe_id}.toml" for c in conversion.converted}
    for stale in out.glob("*.toml"):
        if stale.name not in wanted:
            stale.unlink()
    for c in conversion.converted:
        (out / f"{c.recipe_id}.toml").write_text(c.text)
    if report is not None:
        report.parent.mkdir(parents=True, exist_ok=True)
        report.write_text(render_report(conversion))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("checkout", type=Path, help="a club-3090 checkout")
    parser.add_argument("--out", type=Path, required=True, help="folder for the recipe files")
    parser.add_argument("--report", type=Path, help="where to write the conversion report")
    parser.add_argument("--commit", help="commit to name in `source` (default: HEAD of the checkout)")
    args = parser.parse_args(argv)
    checkout = read_checkout(args.checkout, args.commit)
    conversion = convert_all(checkout)
    write_outputs(conversion, args.out, args.report)
    print(
        f"converted {len(conversion.converted)}, skipped {len(conversion.skipped)} "
        f"(commit {conversion.commit})",
        file=sys.stderr,
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
