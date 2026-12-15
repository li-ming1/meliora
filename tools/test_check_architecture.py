"""用内存清单复现分层与 feature 转发错误，运行时无需修改工作树。"""

import unittest
from unittest.mock import patch

import check_architecture as gate


class ManifestContracts(unittest.TestCase):
    def setUp(self):
        self.root = {
            "workspace": {"members": ["crates/meliora-core", "crates/meliora-playback"]},
            "dependencies": {"meliora-core": "1"},
            "features": {"kugou": ["meliora-core/kugou"]},
        }
        self.core = {"package": {"name": "meliora-core"}, "features": {"kugou": [], "online": []}}
        self.playback = {"package": {"name": "meliora-playback"}}
        self.manifests = {
            gate.ROOT / "Cargo.toml": self.root,
            gate.CRATES / "meliora-core" / "Cargo.toml": self.core,
            gate.CRATES / "meliora-playback" / "Cargo.toml": self.playback,
        }

    def check(self, rule):
        with (
            patch.object(gate, "MEMBER_DIRS", ["meliora-core", "meliora-playback"]),
            patch.object(gate, "load_manifest", self.manifests.__getitem__),
            patch.object(gate, "failures", []) as errors,
        ):
            rule()
            return errors

    def test_renamed_dependency_in_target(self):
        self.core["target"] = {
            "cfg(unix)": {"dependencies": {"view": {"package": "meliora-ui-core"}}}
        }
        self.assertIn("meliora-ui-core", "\n".join(self.check(gate.check_layering)))

    def test_inherited_build_dependency(self):
        self.root["workspace"]["dependencies"] = {"view": {"package": "meliora-ui-core"}}
        self.core["build-dependencies"] = {"view": {"workspace": True}}
        self.assertIn("meliora-ui-core", "\n".join(self.check(gate.check_layering)))

    def test_playback_only_uses_library_in_tests(self):
        deps = {"meliora-library": "1"}
        self.playback["dev-dependencies"] = deps
        self.assertEqual(self.check(gate.check_layering), [])
        self.playback["dependencies"] = deps
        self.assertIn("meliora-library", "\n".join(self.check(gate.check_layering)))

    def test_wrong_feature_on_correct_package(self):
        self.root["features"]["kugou"] = ["meliora-core/online"]
        self.assertIn("kugou", "\n".join(self.check(gate.check_feature_forwarding)))

    def test_forwarding_must_use_the_declared_dependency_name(self):
        self.root["dependencies"] = {"engine": {"package": "meliora-core"}}
        self.assertIn("meliora-core", "\n".join(self.check(gate.check_feature_forwarding)))

    def test_forwarding_uses_dependency_alias(self):
        self.root["dependencies"] = {"engine": {"package": "meliora-core"}}
        self.root["features"]["kugou"] = ["engine/kugou", "dep:qrcode", "tokio/tracing"]
        self.assertEqual(self.check(gate.check_feature_forwarding), [])


if __name__ == "__main__":
    unittest.main()
