"""Generate the bundled chat-model catalogs from Pi's public provider catalogs.

No credentials are read. Endpoints and authentication never come from this data.
Use --source-dir with downloaded <provider>.json files for offline regeneration.

catalog.json is regenerated in full. opencode-go.json is reviewed by hand, so
this script only adds models that file lacks. It never changes or removes an
existing entry. Command Code has no public catalog and is not touched.
"""

import argparse
import hashlib
import json
import os
import tempfile
import time
import urllib.request
from pathlib import Path

PROVIDERS = {
    "openai-codex": ("codex",),
    "anthropic": ("claude", "anthropic"),
    "openai": ("open_ai",),
}
APIS = {
    "openai-codex": {"openai-codex-responses"},
    "anthropic": {"anthropic-messages"},
    "openai": {"openai-responses", "openai-completions"},
}
GO_PROVIDER = "opencode-go"
# Pi records a transport for each Go model. Spore sends every Go model through
# Chat Completions, so the transport only has to be one that Pi knows.
GO_APIS = {
    "anthropic-messages",
    "google-generative-ai",
    "openai-completions",
    "openai-responses",
}
GO_API = "openai-chat"
ROOT = Path(__file__).resolve().parent.parent
OUTPUT = ROOT / "internal/models/data/catalog.json"
GO_OUTPUT = ROOT / "internal/models/data/opencode-go.json"
LIMIT = 8 * 1024 * 1024
THINKING_LEVELS = ("off", "minimal", "low", "medium", "high", "xhigh", "max")

SOURCE_TOO_LARGE = "Catalog source exceeds size limit"

INVALID_ENTRY = "Invalid catalog entry"

INVALID_LIMITS = "Invalid model limits"


class HTTPSRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if not newurl.startswith("https://"):
            raise ValueError("Catalog redirects must use HTTPS")
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def download(url):
    opener = urllib.request.build_opener(HTTPSRedirect())
    deadline = time.monotonic() + 60
    data = bytearray()
    with opener.open(url, timeout=15) as response:
        while True:
            if time.monotonic() > deadline:
                raise ValueError("Catalog download deadline exceeded")
            chunk = response.read(65536)
            if not chunk:
                break
            data.extend(chunk)
            if len(data) > LIMIT:
                raise ValueError(SOURCE_TOO_LARGE)
    return bytes(data)


def text(value, limit):
    if not isinstance(value, str) or not value or len(value.encode()) > limit:
        raise ValueError("Invalid catalog text")
    if any(ord(c) < 32 or ord(c) == 127 for c in value):
        raise ValueError("Control character in catalog text")
    return value


def _bool_flag(value, message):
    if value is None:
        return None
    if type(value) is not bool:
        raise ValueError(message)
    return value


def _thinking_level_map(model):
    raw_map = model.get("thinkingLevelMap")
    if raw_map is None:
        return {}
    if not isinstance(raw_map, dict):
        raise TypeError("Invalid thinking level map")
    unknown = set(raw_map).difference(THINKING_LEVELS)
    if unknown:
        raise ValueError("Unexpected thinking level")
    level_map = {}
    for level in THINKING_LEVELS:
        if level not in raw_map:
            continue
        value = raw_map[level]
        level_map[level] = None if value is None else text(value, 64)
    return level_map


def _thinking_compat(model):
    compat = model.get("compat")
    if compat is None:
        compat = {}
    if not isinstance(compat, dict):
        raise TypeError("Invalid model compatibility metadata")
    thinking_format = compat.get("thinkingFormat")
    if thinking_format is not None:
        thinking_format = text(thinking_format, 64)
    force_adaptive = _bool_flag(
        compat.get("forceAdaptiveThinking"), "Invalid adaptive thinking flag"
    )
    supports_effort = _bool_flag(
        compat.get("supportsReasoningEffort"), "Invalid reasoning effort flag"
    )
    return {
        "thinking_format": thinking_format,
        "force_adaptive": force_adaptive is True,
        "supports_effort": supports_effort is not False,
    }


def reasoning_metadata(model):
    """Extract reasoning capabilities without copying unrelated compatibility data."""
    reasoning = model.get("reasoning", False)
    if type(reasoning) is not bool:
        raise ValueError("Invalid reasoning flag")
    compat = _thinking_compat(model)
    return {
        "reasoning": reasoning,
        "thinking_level_map": _thinking_level_map(model),
        "thinking_format": compat["thinking_format"],
        "force_adaptive_thinking": compat["force_adaptive"],
        "supports_reasoning_effort": compat["supports_effort"],
    }


def _model_limits(model):
    context, output = model.get("contextWindow"), model.get("maxTokens")
    if type(context) is not int or type(output) is not int:
        raise ValueError(INVALID_LIMITS)
    if not 1024 <= context <= 10000000:
        raise ValueError(INVALID_LIMITS)
    if not 1 <= output <= 10000000:
        raise ValueError(INVALID_LIMITS)
    return context, output


def _chat_model(provider, key, model, apis=None):
    if not isinstance(model, dict):
        raise TypeError(INVALID_ENTRY)
    model_id = text(model.get("id"), 256)
    if key not in (model_id, f"chat:{model_id}"):
        raise ValueError("Invalid model identifier")
    if any(c.isspace() for c in model_id):
        raise ValueError("Invalid model identifier")
    name = text(model.get("name"), 128)
    api = model.get("api")
    if api not in (APIS[provider] if apis is None else apis):
        raise ValueError("Unexpected provider or transport in catalog")
    if model.get("provider") != provider:
        raise ValueError("Unexpected provider or transport in catalog")
    context, output = _model_limits(model)
    return model_id, name, api, context, output


def _catalog_entries(routes, facts, reasoning):
    model_id, name, api, context, output = facts
    entries = []
    for route in routes:
        entry = {
            "provider": route,
            "id": model_id,
            "name": name,
            "api": api,
            "context_tokens": context,
            "output_tokens": output,
            "reasoning": reasoning["reasoning"],
            "thinking_level_map": reasoning["thinking_level_map"],
        }
        if reasoning["thinking_format"] is not None:
            entry["thinking_format"] = reasoning["thinking_format"]
        if reasoning["force_adaptive_thinking"]:
            entry["force_adaptive_thinking"] = True
        entry["supports_reasoning_effort"] = reasoning["supports_reasoning_effort"]
        entries.append(entry)
    return entries


def _provider_models(provider, raw, routes, models):
    if len(raw) > LIMIT:
        raise ValueError(SOURCE_TOO_LARGE)
    source = json.loads(raw)
    if not isinstance(source, dict):
        raise TypeError("Invalid provider catalog")
    count = 0
    for key, model in sorted(source.items()):
        if not isinstance(model, dict):
            raise TypeError(INVALID_ENTRY)
        if model.get("type") != "chat":
            continue  # Image generators and classifiers are not coding-agent models.
        facts = _chat_model(provider, key, model)
        models.extend(_catalog_entries(routes, facts, reasoning_metadata(model)))
        count += 1
    if not count:
        raise ValueError("Provider catalog contains no chat models")
    return count


def generate(sources):
    models = []
    provenance = []
    for provider, routes in PROVIDERS.items():
        raw = sources[provider]
        count = _provider_models(provider, raw, routes, models)
        provenance.append(
            {
                "provider": provider,
                "url": f"https://pi.dev/api/models/providers/{provider}",
                "sha256": hashlib.sha256(raw).hexdigest(),
                "chat_models": count,
            }
        )
    if len(models) > 1024:
        raise ValueError("Bundled catalog exceeds protocol capacity")
    return {"version": 1, "sources": provenance, "models": models}


def go_additions(raw, existing):
    """Return Go entries for chat models that `existing` does not list.

    Existing entries are never read for their content, so a reviewed name,
    limit, or level map always wins over Pi's copy.
    """
    if len(raw) > LIMIT:
        raise ValueError(SOURCE_TOO_LARGE)
    source = json.loads(raw)
    if not isinstance(source, dict):
        raise TypeError("Invalid provider catalog")
    known = {entry["id"] for entry in existing}
    additions = []
    chat = 0
    for key, model in sorted(source.items()):
        if not isinstance(model, dict):
            raise TypeError(INVALID_ENTRY)
        if model.get("type") != "chat":
            continue
        chat += 1
        facts = _chat_model(GO_PROVIDER, key, model, GO_APIS)
        if facts[0] in known:
            continue
        reasoning = reasoning_metadata(model)
        # The reviewed file spells the lowest level "none", not Pi's "off".
        reasoning["thinking_level_map"] = {
            ("none" if level == "off" else level): value
            for level, value in reasoning["thinking_level_map"].items()
        }
        model_id, name, _, context, output = facts
        additions.extend(
            _catalog_entries(
                (GO_PROVIDER,), (model_id, name, GO_API, context, output), reasoning
            )
        )
    if not chat:
        raise ValueError("Provider catalog contains no chat models")
    return additions


def merge_go(existing_catalog, additions):
    """Append additions to the reviewed Go catalog in id order."""
    if existing_catalog.get("version") != 1:
        raise ValueError("Unsupported Go catalog version")
    models = existing_catalog["models"] + additions
    if len(models) > 1024:
        raise ValueError("Bundled catalog exceeds protocol capacity")
    models.sort(key=lambda entry: entry["id"])
    return {**existing_catalog, "models": models}


def encode(catalog):
    return (json.dumps(catalog, indent=2, ensure_ascii=False) + "\n").encode()


def write_atomically(target, data):
    target.parent.mkdir(parents=True, exist_ok=True)
    descriptor, temporary = tempfile.mkstemp(prefix=".catalog-", dir=target.parent)
    try:
        with os.fdopen(descriptor, "wb") as output:
            output.write(data)
            output.flush()
            os.fsync(output.fileno())
        os.replace(temporary, target)
    finally:
        if os.path.exists(temporary):
            os.unlink(temporary)


def read_source(args, provider):
    if args.source_dir:
        return (args.source_dir / f"{provider}.json").read_bytes()
    return download(f"https://pi.dev/api/models/providers/{provider}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source-dir", type=Path)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    sources = {provider: read_source(args, provider) for provider in PROVIDERS}
    catalog = generate(sources)
    encoded = encode(catalog)
    go_raw = None
    if not args.source_dir or (args.source_dir / f"{GO_PROVIDER}.json").exists():
        go_raw = read_source(args, GO_PROVIDER)
    go_current = json.loads(GO_OUTPUT.read_bytes())
    additions = go_additions(go_raw, go_current["models"]) if go_raw else []
    if args.check:
        problems = []
        if OUTPUT.read_bytes() != encoded:
            problems.append(
                "Bundled catalog is out of date. Run scripts/update_model_catalog.py."
            )
        if additions:
            names = ", ".join(entry["id"] for entry in additions)
            problems.append(
                f"opencode-go.json lacks {len(additions)} models: {names}. "
                "Run scripts/update_model_catalog.py."
            )
        if problems:
            raise SystemExit("\n".join(problems))
    else:
        write_atomically(OUTPUT, encoded)
        if additions:
            write_atomically(GO_OUTPUT, encode(merge_go(go_current, additions)))
    print(f"Catalog: {len(catalog['models'])} provider/model pairs")
    print(
        f"OpenCode Go: {len(additions)} models {'missing' if args.check else 'added'}"
    )


if __name__ == "__main__":
    main()
