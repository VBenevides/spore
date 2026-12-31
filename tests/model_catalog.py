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


def go_entry(model, api="openai-completions", **change):
    value = {
        "id": model,
        "name": "Fixture Go model",
        "type": "chat",
        "provider": "opencode-go",
        "api": api,
        "contextWindow": 8192,
        "maxTokens": 4096,
        "reasoning": True,
        "baseUrl": "https://ignored.example/",
        "thinkingLevelMap": {"off": None, "low": "low", "high": "high"},
    }
    value.update(change)
    return value


def reviewed(*ids):
    return [
        {
            "provider": "opencode-go",
            "id": model,
            "name": "Reviewed name",
            "api": "openai-chat",
            "context_tokens": 1000000,
            "output_tokens": 1000,
            "reasoning": True,
            "thinking_level_map": {"none": None},
            "supports_reasoning_effort": True,
        }
        for model in ids
    ]


class OpenCodeGo(unittest.TestCase):
    def test_only_missing_chat_models_are_added_and_reviewed_entries_win(self):
        source = {
            "kept": go_entry("kept", name="Pi name", contextWindow=8192),
            "fresh": go_entry("fresh"),
            "image": {"type": "classifier"},
        }
        added = GENERATOR.go_additions(json.dumps(source).encode(), reviewed("kept"))
        self.assertEqual([row["id"] for row in added], ["fresh"])
        self.assertEqual(added[0]["api"], "openai-chat")
        self.assertEqual(added[0]["provider"], "opencode-go")
        # Pi spells the lowest level "off". The reviewed file spells it "none".
        self.assertEqual(
            added[0]["thinking_level_map"], {"none": None, "low": "low", "high": "high"}
        )
        self.assertNotIn("ignored.example", json.dumps(added))

    def test_every_pi_transport_for_go_is_stored_as_chat_completions(self):
        source = {
            api: go_entry(api, api)
            for api in (
                "anthropic-messages",
                "google-generative-ai",
                "openai-completions",
                "openai-responses",
            )
        }
        added = GENERATOR.go_additions(json.dumps(source).encode(), [])
        self.assertEqual({row["api"] for row in added}, {"openai-chat"})
        self.assertEqual(len(added), 4)

    def test_unexpected_go_data_stops_the_run(self):
        for change in [
            {"api": "typesafe-system-one"},
            {"provider": "other"},
            {"contextWindow": True},
            {"name": "bad\x1bname"},
            {"id": "other"},
        ]:
            model = go_entry("fixture")
            model.update(change)
            source = json.dumps({"fixture": model}).encode()
            with self.assertRaises(ValueError, msg=str(change)):
                GENERATOR.go_additions(source, [])
        with self.assertRaises(ValueError):
            GENERATOR.go_additions(b"{}", [])

    def test_merge_keeps_every_reviewed_entry_untouched_and_sorted(self):
        current = {"version": 1, "models": reviewed("b", "d")}
        merged = GENERATOR.merge_go(current, reviewed("c", "a"))
        self.assertEqual([row["id"] for row in merged["models"]], ["a", "b", "c", "d"])
        self.assertEqual(merged["models"][1], current["models"][0])
        with self.assertRaises(ValueError):
            GENERATOR.merge_go({"version": 2, "models": []}, [])

    def test_the_checked_in_go_catalog_round_trips_byte_for_byte(self):
        path = ROOT / "internal/models/data/opencode-go.json"
        raw = path.read_bytes()
        self.assertEqual(GENERATOR.encode(json.loads(raw)), raw)

    def test_keyed_ids_with_a_type_prefix_are_accepted(self):
        model = go_entry("prefixed")
        added = GENERATOR.go_additions(
            json.dumps({"chat:prefixed": model}).encode(), []
        )
        self.assertEqual([row["id"] for row in added], ["prefixed"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
