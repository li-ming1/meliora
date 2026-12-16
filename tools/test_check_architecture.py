"""用内存清单和临时模块树验证架构门禁，运行时无需修改工作树。"""

import json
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

    def test_release_profiles_require_distinct_lto_modes(self):
        release = {"lto": "thin"}
        fat = {"inherits": "release", "lto": "fat"}
        self.root["profile"] = {"release": release, "release-fat": fat}
        self.assertEqual(self.check(gate.check_profile_parity), [])
        fat["lto"] = True  # Cargo 也接受布尔值 true 表示 fat LTO。
        self.assertEqual(self.check(gate.check_profile_parity), [])

        for name, profile, wrong in (("release", release, False), ("release-fat", fat, "thin")):
            original = profile.pop("lto")
            with self.subTest(profile=name, lto="missing"):
                self.assertIn(f"[profile.{name}]", "\n".join(self.check(gate.check_profile_parity)))
            profile["lto"] = wrong
            with self.subTest(profile=name, lto=wrong):
                self.assertIn(f"[profile.{name}]", "\n".join(self.check(gate.check_profile_parity)))
            profile["lto"] = original


class ModuleGraphContracts(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        root = Path(directory.name).resolve()
        self.enterContext(patch.object(gate, "ROOT", root))
        self.enterContext(patch.object(gate, "_CFG_TEST_MODULE_FILES", set()))
        src = root / "src"
        (src / "ui").mkdir(parents=True)
        for name in ("main.rs", "lib.rs"):
            (src / name).write_text("mod ui; mod queue; mod player;", encoding="utf-8")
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
        self.assert_group_cycle(edges)

    def assert_group_cycle(self, edges):
        cycles = [set(group) for group in gate._find_sccs(edges) if len(group) > 1]
        self.assertEqual(cycles, [{"ui::queue", "ui::player"}])

    def test_member_grouped_imports(self):
        edges = gate._module_graph(gate.ROOT)
        self.assert_grouped_edges(edges)

    def test_bin_grouped_imports(self):
        self.assert_grouped_edges(gate._module_graph(gate.ROOT, binary=True))

    def test_relative_imports_resolve_from_the_declaring_module(self):
        src = gate.ROOT / "src"
        (src / "ui.rs").write_text("mod queue; mod player; use self::queue::Entry;", encoding="utf-8")
        (src / "ui/player.rs").write_text(
            "use super::{queue::{self as q, Entry}, super::player::*}; "
            "fn f() { super :: super :: queue :: run(); Self::other(); }",
            encoding="utf-8",
        )
        for edges in (gate._module_graph(gate.ROOT), gate._module_graph(gate.ROOT, binary=True)):
            self.assertEqual(edges["ui"], {"ui::queue"})
            self.assertEqual(edges["ui::player"], {"ui::queue", "player", "queue"})
            self.assert_group_cycle(edges)

    def test_grouped_self_path_and_parent_alias_are_distinct(self):
        paths = set(gate._import_paths("{self::queue::Entry, super::{self as parent, player::*}}"))
        self.assertEqual(paths, {("self", "queue", "Entry"), ("super",), ("super", "player")})

    def test_path_literal_does_not_create_a_reference(self):
        src = gate.ROOT / "src"
        (src / "ui.rs").write_text('#[path = "crate::player.rs"] mod missing;', encoding="utf-8")
        self.assertEqual(gate._module_graph(gate.ROOT)["ui"], set())

    def test_child_import_and_direct_call_resolve_within_current_module(self):
        src = gate.ROOT / "src"
        (src / "ui.rs").write_text(
            "mod player; mod queue; pub use player::{Track as Song, info::*}; "
            "fn play() { queue :: push(); }", encoding="utf-8"
        )
        (src / "ui/player.rs").write_text("use super::Helper;", encoding="utf-8")
        (src / "ui/queue.rs").write_text("", encoding="utf-8")
        for binary in (False, True):
            graph = gate._module_graph(gate.ROOT, binary=binary)
            self.assertEqual(graph["ui"], {"ui::player", "ui::queue"})
            self.assertIn(["ui::player", "ui"], gate._find_sccs(graph))

    def test_external_and_sibling_names_are_not_implicit_children(self):
        nodes = {"queue", "ui", "ui::player", "ui::player::external"}
        source = "use queue::Song; use ::external::Track; other::external::open(); ::external::play();"
        self.assertEqual(gate._module_targets(source, nodes, ("ui", "player")), set())

    def test_visibility_boundary_is_not_an_import(self):
        nodes = {"ui", "ui::queue", "ui::player"}
        source = "pub(in crate::ui) fn open() { super::queue::start(); }"
        self.assertEqual(gate._module_targets(source, nodes, ("ui", "player")), {"ui::queue"})

    def test_declared_module_path_overrides_physical_location(self):
        src = gate.ROOT / "src"
        (src / "ui.rs").write_text(
            'mod queue; #[path = "other.rs"] mod r#type; use self::r#type::Entry;',
            encoding="utf-8",
        )
        (src / "other.rs").write_text("use super::queue::*;", encoding="utf-8")
        (src / "ui/queue.rs").write_text("use super::r#type::Entry;", encoding="utf-8")
        for edges in (gate._module_graph(gate.ROOT), gate._module_graph(gate.ROOT, binary=True)):
            self.assertEqual(edges["ui"], {"ui::type"})
            self.assertEqual(edges["ui::type"], {"ui::queue"})
            self.assertEqual(edges["ui::queue"], {"ui::type"})
            self.assertNotIn("other", edges)

    def test_relative_reference_in_nested_module_uses_full_depth(self):
        src = gate.ROOT / "src"
        (src / "ui/player.rs").write_text("mod detail;", encoding="utf-8")
        (src / "ui/player").mkdir()
        (src / "ui/player/detail.rs").write_text(
            "use super::super::queue::Entry; use super::Helper;", encoding="utf-8"
        )
        for binary in (False, True):
            graph = gate._module_graph(gate.ROOT, binary=binary)
            self.assertEqual(graph["ui::player::detail"], {"ui::queue", "ui::player"})

    def test_path_attribute_in_excluded_source_is_not_a_module(self):
        src = gate.ROOT / "src"
        (src / "main.rs").write_text(
            '// #[path = "ui.rs"] mod comment;\n'
            '#[cfg(test)]\n#[path = "ui.rs"]\nmod fixture;\nmod player;',
            encoding="utf-8",
        )
        self.assertEqual(set(gate._module_graph(gate.ROOT, binary=True)), {"player"})

    def test_graph_report_includes_root_application(self):
        (gate.ROOT / "crates").mkdir()
        output = StringIO()
        with redirect_stdout(output):
            gate.print_module_graph()
        self.assertIn("meliora (bin)\t5 节点\t4 边", output.getvalue())

    def test_graph_json_keeps_isolated_modules_and_real_edges(self):
        (gate.ROOT / "crates").mkdir()
        output = StringIO()
        with redirect_stdout(output):
            gate.print_module_graph(as_json=True)
        graph = json.loads(output.getvalue())["meliora (bin)"]
        self.assertEqual(graph["ui"], [])
        self.assertEqual(graph["ui::player"], ["player", "ui::queue"])

    def test_production_testing_module_name_cannot_hide_a_cycle(self):
        src = gate.ROOT / "src"
        (src / "lib.rs").write_text("mod testing; mod player;", encoding="utf-8")
        (src / "testing.rs").write_text("use crate::player::Player;", encoding="utf-8")
        (src / "player.rs").write_text("use crate::testing::Fixture;", encoding="utf-8")
        graph = gate._module_graph(gate.ROOT)
        self.assertEqual(graph, {"testing": {"player"}, "player": {"testing"}})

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
        member = gate.ROOT / "src/project"
        src = member / "src"
        (src / "scan/artwork").mkdir(parents=True)
        (src / "lib.rs").write_text("mod scan; mod store;", encoding="utf-8")
        (src / "store.rs").write_text("", encoding="utf-8")
        (src / "scan/mod.rs").write_text("mod artwork;", encoding="utf-8")
        (src / "scan/artwork/mod.rs").write_text("mod processing;", encoding="utf-8")
        (src / "scan/artwork/processing.rs").write_text("use crate::store::*;", encoding="utf-8")
        self.assertEqual(gate._module_graph(member), {
            "scan": set(), "scan::artwork": set(),
            "scan::artwork::processing": {"store"}, "store": set(),
        })

    def test_member_sibling_cycle_below_second_level(self):
        src = gate.ROOT / "src"
        (src / "ui/player.rs").write_text("mod load; mod save;", encoding="utf-8")
        (src / "ui/player").mkdir()
        (src / "ui/player/load.rs").write_text("use super::save::Row;", encoding="utf-8")
        (src / "ui/player/save.rs").write_text("use super::load::Row;", encoding="utf-8")
        cycles = gate._find_sccs(gate._module_graph(gate.ROOT))
        self.assertIn({"ui::player::load", "ui::player::save"}, [set(c) for c in cycles])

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
