"""Offline validation of the model-catalog generator."""

import importlib.util
import json
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SPEC = importlib.util.spec_from_file_location(
    "catalog_generator", ROOT / "scripts/update_model_catalog.py"
)
assert SPEC is not None and SPEC.loader is not None
GENERATOR = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GENERATOR)


def entry(provider, model="fixture"):
    return {
        "id": model,
        "name": "Fixture model",
        "type": "chat",
        "provider": provider,
        "api": min(GENERATOR.APIS[provider]),
        "contextWindow": 8192,
        "maxTokens": 4096,
        "baseUrl": "https://ignored.example/",
    }


def sources():
    return {
        provider: json.dumps({"fixture": entry(provider)}).encode()
        for provider in GENERATOR.PROVIDERS
    }


class Catalog(unittest.TestCase):
    def test_routes_and_all_chat_models_survive_generation_without_endpoints(self):
        inputs = sources()
        data = {
            "fixture": entry("openai"),
            "second": entry("openai", "second"),
            "image": {"type": "image"},
        }
        inputs["openai"] = json.dumps(data).encode()
        result = GENERATOR.generate(inputs)
        self.assertEqual(len(result["models"]), 5)
        self.assertEqual(
            {row["provider"] for row in result["models"]},
            {"codex", "claude", "anthropic", "open_ai"},
        )
        self.assertNotIn("ignored.example", json.dumps(result))
        self.assertTrue(all(source["sha256"] for source in result["sources"]))

    def test_bad_ids_transports_limits_and_empty_sources_do_not_replace_catalog(self):
        for change in [
            {"id": "wrong"},
            {"api": "unknown"},
            {"contextWindow": True},
            {"maxTokens": 0},
            {"name": "bad\x1bname"},
        ]:
            inputs = sources()
            model = entry("openai")
            model.update(change)
            inputs["openai"] = json.dumps({"fixture": model}).encode()
            with self.assertRaises(ValueError):
                GENERATOR.generate(inputs)
        inputs = sources()
        inputs["openai"] = b"{}"
        with self.assertRaises(ValueError):
            GENERATOR.generate(inputs)

    def test_protocol_capacity_is_enforced(self):
        inputs = sources()
        inputs["openai"] = json.dumps(
            {
                f"model-{index}": entry("openai", f"model-{index}")
                for index in range(1025)
            }
        ).encode()
        with self.assertRaisesRegex(ValueError, "capacity"):
            GENERATOR.generate(inputs)


if __name__ == "__main__":
    unittest.main(verbosity=2)
