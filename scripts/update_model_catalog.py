"""Generate the bundled chat-model catalog from Pi's public provider catalogs.

No credentials are read. Endpoints and authentication never come from this data.
Use --source-dir with downloaded <provider>.json files for offline regeneration.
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
ROOT = Path(__file__).resolve().parent.parent
OUTPUT = ROOT / "crates/spore-models/data/catalog.json"
LIMIT = 8 * 1024 * 1024
THINKING_LEVELS = ("off", "minimal", "low", "medium", "high", "xhigh", "max")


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
                raise ValueError("Catalog source exceeds size limit")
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
        raise ValueError("Invalid model limits")
    if not 1024 <= context <= 10000000:
        raise ValueError("Invalid model limits")
    if not 1 <= output <= 10000000:
        raise ValueError("Invalid model limits")
    return context, output


def _chat_model(provider, key, model):
    if not isinstance(model, dict):
        raise TypeError("Invalid catalog entry")
    model_id = text(model.get("id"), 256)
    if model_id != key:
        raise ValueError("Invalid model identifier")
    if any(c.isspace() for c in model_id):
        raise ValueError("Invalid model identifier")
    name = text(model.get("name"), 128)
    api = model.get("api")
    if api not in APIS[provider]:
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
        raise ValueError("Catalog source exceeds size limit")
    source = json.loads(raw)
    if not isinstance(source, dict):
        raise TypeError("Invalid provider catalog")
    count = 0
    for key, model in sorted(source.items()):
        if not isinstance(model, dict):
            raise TypeError("Invalid catalog entry")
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source-dir", type=Path)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    sources = {}
    for provider in PROVIDERS:
        sources[provider] = (
            (args.source_dir / f"{provider}.json").read_bytes()
            if args.source_dir
            else download(f"https://pi.dev/api/models/providers/{provider}")
        )
    catalog = generate(sources)
    encoded = (json.dumps(catalog, indent=2, ensure_ascii=False) + "\n").encode()
    if args.check:
        if OUTPUT.read_bytes() != encoded:
            raise SystemExit(
                "Bundled catalog is out of date. Run scripts/update_model_catalog.py."
            )
    else:
        OUTPUT.parent.mkdir(parents=True, exist_ok=True)
        descriptor, temporary = tempfile.mkstemp(prefix=".catalog-", dir=OUTPUT.parent)
        try:
            with os.fdopen(descriptor, "wb") as output:
                output.write(encoded)
                output.flush()
                os.fsync(output.fileno())
            os.replace(temporary, OUTPUT)
        finally:
            if os.path.exists(temporary):
                os.unlink(temporary)
    print(f"Catalog: {len(catalog['models'])} provider/model pairs")


if __name__ == "__main__":
    main()
