"""用内存清单和临时模块树验证架构门禁，运行时无需修改工作树。"""

import unittest
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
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


class ModuleGraphContracts(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        root = Path(directory.name).resolve()
        self.enterContext(patch.object(gate, "ROOT", root))
        self.enterContext(patch.object(gate, "_CFG_TEST_MODULE_FILES", set()))
        src = root / "src"
        (src / "ui").mkdir(parents=True)
        (src / "main.rs").write_text("mod ui; mod queue; mod player;", encoding="utf-8")
        (src / "ui.rs").write_text("mod queue; mod player;", encoding="utf-8")
        (src / "ui/queue.rs").write_text("use crate::ui::player::Track;", encoding="utf-8")
        (src / "ui/player.rs").write_text(
            """use crate::{
                ui::{queue::{self as q, Entry}, player::Track},
                player::*,
            };
            // use crate::queue::Entry;
            #[cfg(test)]
            mod tests { use crate::queue::Entry; }
            """,
            encoding="utf-8",
        )
        (src / "queue.rs").write_text('', encoding="utf-8")
        (src / "player.rs").write_text('fn f() { crate::queue::run(); }', encoding="utf-8")

    def assert_grouped_edges(self, edges):
        self.assertEqual(edges["ui::player"], {"ui::queue", "player"})
        self.assertEqual(edges["player"], {"queue"})
        cycles = [set(group) for group in gate._find_sccs(edges) if len(group) > 1]
        self.assertEqual(cycles, [{"ui::queue", "ui::player"}])

    def test_member_grouped_imports(self):
        _, edges = gate._module_graph(gate.ROOT)
        self.assert_grouped_edges(edges)

    def test_bin_grouped_imports(self):
        self.assert_grouped_edges(gate._bin_module_graph())

    def test_graph_report_includes_root_application(self):
        (gate.ROOT / "crates").mkdir()
        output = StringIO()
        with redirect_stdout(output):
            gate.print_module_graph()
        self.assertIn("meliora (bin)\t5 节点\t4 边", output.getvalue())

    def test_nested_imports_preserve_parent_and_ignore_aliases(self):
        paths = set(gate._import_paths("ui::{queue::{self as q, Entry as E}, player::*}"))
        self.assertEqual(paths, {("ui", "queue"), ("ui", "queue", "Entry"), ("ui", "player")})

    def test_longest_known_module_owns_qualified_paths(self):
        nodes = {"ui", "ui::queue", "queue", "storage"}
        for source in (
            "use crate::{ui::{queue::Entry}, storage::File as F};",
            "pub use crate :: ui :: queue :: Entry; use crate::storage::*;",
            "fn run() { crate :: ui :: queue :: run(); crate::storage::save(); }",
        ):
            with self.subTest(source=source):
                self.assertEqual(gate._module_targets(source, nodes), {"ui::queue", "storage"})

    def test_comments_strings_and_test_items_add_no_edges(self):
        source = '''
            // use crate::queue::*;
            const TEXT: &str = "use crate::queue::Entry;";
            const RAW: &str = r#"crate::queue::Entry"#;
            #[cfg(test)]
            fn example() { crate::queue::run(); }
            #[cfg(not(test))]
            fn production() { crate::player::run(); }
        '''
        text = gate._drop_cfg_test_blocks(gate._strip_comments_and_strings(source))
        self.assertEqual(gate._module_targets(text, {"queue", "player"}), {"player"})

    def test_member_path_is_relative_to_its_source_root(self):
        self.assertEqual(gate._module_node(Path("scan/artwork/processing.rs")), "scan::artwork")
        self.assertEqual(gate._module_node(Path("scan/mod.rs")), "scan")
        self.assertIsNone(gate._module_node(Path("lib.rs")))

    def test_standalone_grouped_glob_keeps_its_parent(self):
        self.assertEqual(gate._module_targets("use crate::ui::{*};", {"ui"}), {"ui"})
        self.assertEqual(
            gate._module_targets("use crate::{ui::{*}, storage::*};", {"ui", "storage"}),
            {"ui", "storage"},
        )

    def test_raw_identifiers_and_aliases_keep_the_original_module(self):
        nodes = {"ui", "ui::queue", "type"}
        for source in ("use crate::ui as r#queue;", "use crate::ui as\n\tr#queue;"):
            with self.subTest(source=source):
                self.assertEqual(gate._module_targets(source, nodes), {"ui"})
        for source in ("use crate::r#type::Item;", "fn run() { crate::r#type::run(); }"):
            with self.subTest(source=source):
                self.assertEqual(gate._module_targets(source, nodes), {"type"})


if __name__ == "__main__":
    unittest.main()
