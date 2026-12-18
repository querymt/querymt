#!/usr/bin/env python3
"""Generate QueryMT recipes from Unsloth model guides: one recipe per memory tier.

Each model has a spec file in scripts/recipes/unsloth/<model>.yml. The spec holds what the Unsloth
guide says (sampler rows, memory tiers, reasoning modes). The generator adds what the Hugging Face
repository says: the commit, the files of each quant and their sizes, the license, the vision
projector. Nothing is scraped from the guide pages.

The repository listings are read from a recorded folder (scripts/recipes/unsloth/hub) so a run is
reproducible; `--refresh` fetches them again from huggingface.co and records them.

    python scripts/recipes/unsloth.py --out recipes/unsloth --report recipes/unsloth/REPORT.md
"""

from __future__ import annotations

import argparse
import dataclasses
import json
import re
import sys
import urllib.request
from pathlib import Path

import yaml

sys.path.insert(0, str(Path(__file__).parent))

from club3090 import EXPERTS_ON_CPU, toml_lines, toml_value  # noqa: E402

HERE = Path(__file__).parent
SPECS = HERE / "unsloth" / "models"
HUB = HERE / "unsloth" / "hub"
DOCS = "https://unsloth.ai/docs/models"
AUTHOR = "Unsloth"
STATUS = "experimental"
# `size_bytes`, `caveats` and the id have limits in the recipe format.
ID_MAX = 64
TITLE_MAX = 120

LICENSES = {"apache-2.0": "Apache-2.0", "mit": "MIT"}
SPLIT = re.compile(r"^(?P<stem>.+)-(?P<index>\d{5})-of-(?P<count>\d{5})\.gguf$")
# Files of a repository that are never the model: projectors, drafters, MTP heads, engram tables.
SIDE_FILES = re.compile(r"mmproj|mtp|dspark|dflash|imatrix", re.IGNORECASE)


class SpecError(Exception):
    pass


# ---- the Hugging Face repository --------------------------------------------------------


@dataclasses.dataclass
class Repo:
    repo: str
    sha: str
    license: str | None
    files: dict[str, int]  # path -> size in bytes
    # path -> whether the GGUF header lists MTP (`nextn`) tensors; only files that were probed.
    heads: dict[str, bool] = dataclasses.field(default_factory=dict)


def hub_name(repo: str) -> str:
    return repo.split("/", 1)[1]


def fetch_json(url: str):
    request = urllib.request.Request(url, headers={"User-Agent": "querymt-recipes"})
    with urllib.request.urlopen(request, timeout=60) as response:
        return json.load(response)


# A GGUF header (metadata and tensor list) is far smaller than this, even with a tokenizer.
HEADER_BYTES = 32 * 1024 * 1024
NEXTN = b"nextn."


def probe_head(repo: str, sha: str, path: str) -> bool:
    """Whether the GGUF file `path` lists MTP (`nextn`) tensors in its header."""
    url = f"https://huggingface.co/{repo}/resolve/{sha}/{path}"
    request = urllib.request.Request(
        url, headers={"User-Agent": "querymt-recipes", "Range": f"bytes=0-{HEADER_BYTES - 1}"}
    )
    with urllib.request.urlopen(request, timeout=300) as response:
        data = response.read(HEADER_BYTES)
    if data[:4] != b"GGUF":
        raise SpecError(f"{repo}: `{path}` is not a GGUF file")
    return NEXTN in data


def refresh(repo: str, hub: Path, mtp_quants: list[str] | None = None) -> None:
    """Record the listing and the card of `repo` into `hub`.

    For each quant in `mtp_quants` the header of every file is read to see whether it carries the
    MTP head, and the answer is recorded too.
    """
    info = fetch_json(f"https://huggingface.co/api/models/{repo}")
    tree = fetch_json(f"https://huggingface.co/api/models/{repo}/tree/main?recursive=1")
    if not isinstance(tree, list) or not tree:
        raise SpecError(f"{repo}: empty file listing")
    card = info.get("cardData") or {}
    slim_info = {
        "id": info["id"],
        "sha": info["sha"],
        "lastModified": info.get("lastModified"),
        "cardData": {"license": card.get("license"), "license_name": card.get("license_name")},
    }
    slim_tree = [{"path": e["path"], "size": e.get("size", 0)} for e in tree if e.get("type") == "file"]
    hub.mkdir(parents=True, exist_ok=True)
    name = hub_name(repo)
    (hub / f"{name}.model.json").write_text(json.dumps(slim_info, indent=2) + "\n")
    (hub / f"{name}.tree.json").write_text(json.dumps(slim_tree, indent=2) + "\n")
    heads_path = hub / f"{name}.heads.json"
    if mtp_quants:
        listing = Repo(info["id"], info["sha"], None, {e["path"]: int(e["size"]) for e in slim_tree})
        heads = {}
        for quant in mtp_quants:
            for path in quant_files(listing, quant):
                heads[path] = probe_head(info["id"], info["sha"], path)
        heads_path.write_text(json.dumps(dict(sorted(heads.items())), indent=2) + "\n")
    elif heads_path.exists():
        heads_path.unlink()


def read_repo(repo: str, hub: Path) -> Repo:
    name = hub_name(repo)
    try:
        info = json.loads((hub / f"{name}.model.json").read_text())
        tree = json.loads((hub / f"{name}.tree.json").read_text())
    except OSError as error:
        raise SpecError(f"{repo}: no recorded listing in {hub} ({error}); run with --refresh") from error
    card = info.get("cardData") or {}
    license_id = card.get("license")
    if license_id == "other":
        license_id = card.get("license_name")
    heads_path = hub / f"{name}.heads.json"
    heads = json.loads(heads_path.read_text()) if heads_path.exists() else {}
    return Repo(
        repo=repo,
        sha=info["sha"],
        license=LICENSES.get(license_id, license_id),
        files={entry["path"]: int(entry["size"]) for entry in tree},
        heads=heads,
    )


def quant_files(repo: Repo, quant: str) -> list[str]:
    """The files of `quant`, in load order: the parts of a split model, or the one file.

    A quant is either a folder `<quant>/` with `<name>-00001-of-0000N.gguf` parts, or one
    top-level file `<name>-<quant>.gguf`.
    """
    in_folder = sorted(p for p in repo.files if p.startswith(f"{quant}/") and p.endswith(".gguf"))
    if in_folder:
        parts = [p for p in in_folder if SPLIT.match(p.rsplit("/", 1)[1])]
        if not parts or len(parts) != len(in_folder):
            raise SpecError(f"{repo.repo}: `{quant}/` holds files that are not split parts")
        count = int(SPLIT.match(parts[0].rsplit("/", 1)[1]).group("count"))
        stems = {SPLIT.match(p.rsplit("/", 1)[1]).group("stem") for p in parts}
        if count != len(parts) or len(stems) != 1:
            raise SpecError(f"{repo.repo}: `{quant}/` has {len(parts)} of {count} parts")
        return parts
    single = sorted(
        p
        for p in repo.files
        if "/" not in p and p.endswith(f"-{quant}.gguf") and not SIDE_FILES.search(p)
    )
    if len(single) != 1:
        raise SpecError(f"{repo.repo}: quant `{quant}` matches {len(single)} files {single}")
    return single


# ---- specs ------------------------------------------------------------------------------


@dataclasses.dataclass
class Tier:
    quant: str
    vram_gb: float | None
    ram_gb: float | None
    sampler: dict
    config: dict
    note: str | None


@dataclasses.dataclass
class Spec:
    id: str
    title: str
    page: str
    repo: str
    mmproj: str | None
    config: dict
    variants: list[dict]
    caveats: list[str]
    tiers: list[Tier]
    waiting: list[dict]
    # Keep the Mixture-of-Experts weights in RAM (llama.cpp `-cmoe`), the rest on the GPU.
    experts_on_cpu: bool = False
    # Let the provider pick the MoE cache arguments from free device memory at load time
    # (`moe_cache_fit`, llama.cpp `--moe-cache-fit`), and why it is or is not set (REPORT.md).
    moe_cache_fit: bool = False
    moe_cache_fit_reason: str = ""


def load_spec(path: Path) -> Spec:
    raw = yaml.safe_load(path.read_text())
    try:
        tiers = [
            Tier(
                quant=str(t["quant"]),
                vram_gb=t.get("vram_gb"),
                ram_gb=t.get("ram_gb"),
                sampler=t.get("sampler") or {},
                config=t.get("config") or {},
                note=t.get("note"),
            )
            for t in raw["tiers"]
        ]
        spec = Spec(
            id=raw["id"],
            title=raw["title"],
            page=raw["page"],
            repo=raw["repo"],
            mmproj=raw.get("mmproj"),
            config=raw.get("config") or {},
            variants=raw.get("variants") or [],
            caveats=raw.get("caveats") or [],
            tiers=tiers,
            waiting=raw.get("waiting") or [],
            experts_on_cpu=raw.get("experts_on_cpu", False),
            moe_cache_fit=raw.get("moe_cache_fit", False),
            moe_cache_fit_reason=raw.get("moe_cache_fit_reason", ""),
        )
        if not isinstance(spec.experts_on_cpu, bool):
            raise SpecError(f"{path.name}: experts_on_cpu must be true or false")
        if not isinstance(spec.moe_cache_fit, bool):
            raise SpecError(f"{path.name}: moe_cache_fit must be true or false")
        if not isinstance(spec.moe_cache_fit_reason, str) or not spec.moe_cache_fit_reason.strip():
            raise SpecError(
                f"{path.name}: moe_cache_fit_reason must say why moe_cache_fit is or is not set"
            )
    except (KeyError, TypeError) as error:
        raise SpecError(f"{path.name}: missing or malformed key {error}") from error
    for t in spec.tiers:
        if t.vram_gb is None and t.ram_gb is None:
            raise SpecError(f"{path.name}: tier `{t.quant}` needs vram_gb or ram_gb")
    for v in spec.variants:
        if not {"id", "name", "config"} <= v.keys():
            raise SpecError(f"{path.name}: a variant needs id, name and config")
    # The session's reasoning effort, set in the client, replaces a recipe's: recipes refuse it.
    tables = [spec.config, *(t.config for t in spec.tiers), *(v["config"] for v in spec.variants)]
    if any(SESSION_KEY in table for table in tables):
        raise SpecError(f"{path.name}: `{SESSION_KEY}` is the session's; a recipe cannot set it")
    return spec


SESSION_KEY = "reasoning_effort"


def uses_mtp(options: dict) -> bool:
    speculative = options.get("speculative")
    return isinstance(speculative, dict) and speculative.get("type") == "mtp"


def mtp_quants(spec: Spec) -> list[str]:
    """The quants of `spec` whose recipes run MTP (in the recipe or in a variant)."""
    if uses_mtp(spec.config) or any(uses_mtp(v["config"]) for v in spec.variants):
        return [t.quant for t in spec.tiers]
    return []


def require_mtp_head(spec: Spec, repo: Repo, quant: str, files: list[str]) -> None:
    """Refuse an MTP recipe for a quant whose GGUF does not carry the MTP head."""
    known = [repo.heads[p] for p in files if p in repo.heads]
    if len(known) != len(files):
        raise SpecError(
            f"{spec.id}: `{quant}` runs MTP but its header was not checked; run with --refresh"
        )
    if not any(known):
        raise SpecError(f"{spec.id}: `{quant}` runs MTP but its GGUF has no MTP (nextn) tensors")


# ---- building recipes -------------------------------------------------------------------


@dataclasses.dataclass
class Generated:
    recipe_id: str
    spec_id: str
    quant: str
    size_bytes: int
    requires: dict
    text: str


def slug(quant: str) -> str:
    return re.sub(r"[^a-z0-9]+", "-", quant.lower()).strip("-")


def number(value):
    return int(value) if float(value).is_integer() else float(value)


def tier_label(tier: Tier) -> str:
    if tier.vram_gb is not None and tier.ram_gb is not None:
        return f"{number(tier.vram_gb)} GB GPU + {number(tier.ram_gb)} GB RAM"
    if tier.vram_gb is not None:
        return f"{number(tier.vram_gb)} GB GPU"
    return f"{number(tier.ram_gb)} GB RAM"


def hf(repo: str, path: str) -> str:
    return f"hf:{repo}:{path}"


# The provider's fit measures the model and its MTP head but not the multimodal projector, which
# loads onto the GPU afterwards. The fit leaves `fit_margin_mib` free (1024 unless set), so a
# recipe with a projector reserves its weights and a compute buffer on top (the buffer was 248 MiB
# for the Qwen3.8 27B projector), or the context a fit picks cannot be created on a full GPU.
PROVIDER_FIT_MARGIN_MIB = 1024
PROJECTOR_COMPUTE_MIB = 512
MARGIN_STEP_MIB = 256


def fit_margin_mib(projector_bytes: int) -> int:
    """The `fit_margin_mib` of a recipe whose projector (`projector_bytes`) is loaded on the GPU."""
    weights = -(-projector_bytes // (1024 * 1024))
    wanted = PROVIDER_FIT_MARGIN_MIB + weights + PROJECTOR_COMPUTE_MIB
    return -(-wanted // MARGIN_STEP_MIB) * MARGIN_STEP_MIB


def build(spec: Spec, tier: Tier, repo: Repo) -> Generated:
    files = quant_files(repo, tier.quant)
    if tier.quant in mtp_quants(spec):
        require_mtp_head(spec, repo, tier.quant, files)
    total = sum(repo.files[p] for p in files)
    mmproj = None
    if spec.mmproj:
        if spec.mmproj not in repo.files:
            raise SpecError(f"{spec.id}: projector `{spec.mmproj}` is not in {repo.repo}")
        mmproj = hf(repo.repo, spec.mmproj)
        total += repo.files[spec.mmproj]

    # The sampler of a small quant replaces the guide's sampler, in the recipe and in every
    # variant that sets the same key.
    config = {**spec.config, **tier.sampler, **tier.config}
    if spec.experts_on_cpu:
        overrides = list(config.get("override_tensor", []))
        if EXPERTS_ON_CPU not in overrides:
            overrides.append(EXPERTS_ON_CPU)
        config["override_tensor"] = overrides
    if mmproj and "fit_margin_mib" not in config:
        config["fit_margin_mib"] = fit_margin_mib(repo.files[spec.mmproj])
    if spec.moe_cache_fit:
        config["moe_cache_fit"] = True
    variants = []
    for v in spec.variants:
        options = dict(v["config"])
        for key, value in tier.sampler.items():
            if key in options:
                options[key] = value
        variants.append({"id": v["id"], "name": v["name"], "config": options})

    recipe_id = f"{spec.id}-{slug(tier.quant)}"
    if len(recipe_id) > ID_MAX:
        raise SpecError(f"recipe id `{recipe_id}` is longer than {ID_MAX} characters")
    title = f"{spec.title} {tier.quant}, {tier_label(tier)}"
    if len(title) > TITLE_MAX:
        raise SpecError(f"title of `{recipe_id}` is longer than {TITLE_MAX} characters")
    caveats = [*spec.caveats, *([tier.note] if tier.note else [])]
    for caveat in caveats:
        if len(caveat) > 300:
            raise SpecError(f"a caveat of `{recipe_id}` is longer than 300 characters")

    requires = {"vram_gb": tier.vram_gb, "ram_gb": tier.ram_gb}
    recipe = {
        "id": recipe_id,
        "title": title,
        "source": spec.page,
        "author": AUTHOR,
        "license": repo.license,
        "status": STATUS,
        "caveats": caveats,
        "model": {
            "ref": hf(repo.repo, files[0]),
            "mmproj": mmproj,
            "revision": repo.sha,
            "size_bytes": total,
        },
        "config": config,
        "variants": variants,
        "requires": {k: number(v) for k, v in requires.items() if v is not None},
    }
    return Generated(recipe_id, spec.id, tier.quant, total, recipe["requires"], render_recipe(recipe))


def render_recipe(recipe: dict) -> str:
    lines = [
        "# Generated from an Unsloth model guide (https://unsloth.ai/docs) by scripts/recipes/unsloth.py.",
        "# Do not edit by hand; change the spec in scripts/recipes/unsloth/models and re-run the generator.",
        "format = 1",
    ]
    for key in ("id", "title", "source", "author", "license", "status", "caveats"):
        value = recipe[key]
        if value not in (None, []):
            lines.append(f"{key} = {toml_value(value)}")
    lines += ["", "[provider]", 'factory = "llama_cpp"']
    model = recipe["model"]
    lines += ["", "[model]", f'ref = {toml_value(model["ref"])}']
    for key in ("mmproj", "revision", "size_bytes"):
        if model.get(key) is not None:
            lines.append(f"{key} = {toml_value(model[key])}")
    if recipe["config"]:
        lines += ["", "[config]"] + toml_lines(recipe["config"])
    for variant in recipe["variants"]:
        lines += ["", "[[variant]]", f'id = {toml_value(variant["id"])}', f'name = {toml_value(variant["name"])}']
        lines += ["", "[variant.config]"] + toml_lines(variant["config"])
    lines += ["", "[requires]"] + toml_lines(recipe["requires"])
    return "\n".join(lines) + "\n"


# ---- running ----------------------------------------------------------------------------


@dataclasses.dataclass
class Run:
    specs: list[Spec]
    repos: dict[str, Repo]
    generated: list[Generated]


def generate_all(spec_dir: Path, hub: Path, do_refresh: bool = False) -> Run:
    specs = [load_spec(p) for p in sorted(spec_dir.glob("*.yml"))]
    if not specs:
        raise SpecError(f"no specs in {spec_dir}")
    repos: dict[str, Repo] = {}
    for spec in specs:
        if spec.repo not in repos:
            if do_refresh:
                quants = sorted({q for s in specs if s.repo == spec.repo for q in mtp_quants(s)})
                refresh(spec.repo, hub, quants)
            repos[spec.repo] = read_repo(spec.repo, hub)
    generated = [build(spec, tier, repos[spec.repo]) for spec in specs for tier in spec.tiers]
    ids = [g.recipe_id for g in generated]
    for duplicate in sorted({i for i in ids if ids.count(i) > 1}):
        raise SpecError(f"two tiers generate the id `{duplicate}`")
    return Run(specs, repos, generated)


def gb(size_bytes: int) -> str:
    return f"{size_bytes / 1e9:.1f} GB"


def render_report(run: Run) -> str:
    lines = [
        "# Unsloth recipes report",
        "",
        "Generated from the Unsloth model guides (https://unsloth.ai/docs/models) by",
        "`scripts/recipes/unsloth.py` (see `recipes/NOTICE`). The model files come from the",
        "Hugging Face repositories below, pinned to the named commit.",
        "",
        f"- Recipes: {len(run.generated)}",
        f"- Models: {len(run.specs)}",
        "",
        "## Recipes",
        "",
        "| Recipe | Quant | Download | Needs |",
        "|--------|-------|---------:|-------|",
    ]
    by_spec = {s.id: s for s in run.specs}
    for g in run.generated:
        needs = ", ".join(f"{k.removesuffix('_gb').upper()} {v} GB" for k, v in g.requires.items())
        lines.append(f"| `{g.recipe_id}` | `{g.quant}` | {gb(g.size_bytes)} | {needs} |")
    lines += ["", "## Models", "", "| Model | Guide | Repository | Commit |", "|-------|-------|------------|--------|"]
    for spec in run.specs:
        repo = run.repos[spec.repo]
        lines.append(f"| {spec.title} | {spec.page} | `{spec.repo}` | `{repo.sha}` |")
    lines += [
        "",
        "## MoE cache fit",
        "",
        "Whether the recipes of a model set `moe_cache_fit = true`, which lets the provider pick",
        "the MoE cache arguments (experts in RAM, cache size, ubatch) from free device memory.",
        "",
        "| Model | `moe_cache_fit` | Why |",
        "|-------|-----------------|-----|",
    ]
    for spec in run.specs:
        reason = " ".join(spec.moe_cache_fit_reason.split()).replace("|", "\\|")
        lines.append(f"| {spec.title} | {'true' if spec.moe_cache_fit else 'not set'} | {reason} |")
    lines += ["", "## Waiting", "", "Parts of the guides left out until QueryMT supports them.", ""]
    lines += ["| Model | Left out | Reason |", "|-------|----------|--------|"]
    for spec in run.specs:
        for item in spec.waiting:
            reason = " ".join(str(item["reason"]).split()).replace("|", "\\|")
            lines.append(f"| {by_spec[spec.id].title} | {item['what']} | {reason} |")
    return "\n".join(lines) + "\n"


def write_outputs(run: Run, out: Path, report: Path | None) -> None:
    out.mkdir(parents=True, exist_ok=True)
    wanted = {f"{g.recipe_id}.toml" for g in run.generated}
    for stale in out.glob("*.toml"):
        if stale.name not in wanted:
            stale.unlink()
    for g in run.generated:
        (out / f"{g.recipe_id}.toml").write_text(g.text)
    if report is not None:
        report.parent.mkdir(parents=True, exist_ok=True)
        report.write_text(render_report(run))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--specs", type=Path, default=SPECS, help="folder of model specs")
    parser.add_argument("--hub", type=Path, default=HUB, help="folder of recorded repository listings")
    parser.add_argument("--refresh", action="store_true", help="fetch the listings again and record them")
    parser.add_argument("--out", type=Path, required=True, help="folder for the recipe files")
    parser.add_argument("--report", type=Path, help="where to write the report")
    args = parser.parse_args(argv)
    try:
        run = generate_all(args.specs, args.hub, args.refresh)
    except SpecError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    write_outputs(run, args.out, args.report)
    print(f"generated {len(run.generated)} recipes from {len(run.specs)} models", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
