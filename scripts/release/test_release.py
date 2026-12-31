#!/usr/bin/env python3
"""Release-channel and artifact-integrity checks without registry writes."""
from contextlib import closing, redirect_stdout
import ast
import hashlib
import io
import json
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tarfile
import tempfile
import unittest
from types import SimpleNamespace
from unittest.mock import patch

import assemble_release
import build_packages
import host_upgrade_drill as drill
from build_packages import ROOT, copy_contract_docs, python_version
from mcp_catalog import DOMAIN_TOOLS, validate_stdio_tools
import publish_npm


class ReleaseChecks(unittest.TestCase):
    def test_license_bundle_includes_vendored_runtime_and_build_dependencies(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            packages = []
            for name, source in [("awr-cli", None), ("awr-mcp", None), ("awr-core", None),
                                 ("vendored-parser", None), ("build-helper", None),
                                 ("registry-dep", "registry+example"), ("dev-only", None),
                                 ("unused-vendor", None), ("awr-server", None), ("server-tls", "registry+example")]:
                base = root / name
                base.mkdir()
                (base / "LICENSE").write_text(f"Synthetic license for {name}\n")
                packages.append({"id": name, "name": name, "version": "1.0.0",
                                 "source": source, "manifest_path": str(base / "Cargo.toml"),
                                 "license": "MIT", "repository": f"https://example.org/{name}"})
            def dependency(name, kind=None):
                return {"pkg": name, "dep_kinds": [{"kind": kind}]}
            nodes = [{"id": p["id"], "deps": []} for p in packages]
            nodes[0]["deps"] = [dependency("awr-core"), dependency("vendored-parser"),
                                dependency("build-helper", "build"), dependency("dev-only", "dev")]
            nodes[1]["deps"] = [dependency("awr-core"), dependency("registry-dep")]
            server = next(node for node in nodes if node["id"] == "awr-server")
            server["deps"] = [dependency("awr-core"), dependency("server-tls"),
                              dependency("dev-only", "dev")]
            metadata = {"packages": packages, "resolve": {"nodes": nodes},
                        "workspace_members": ["awr-cli", "awr-mcp", "awr-core", "awr-server"]}
            with patch.object(build_packages, "run", return_value=json.dumps(metadata)):
                notices, inventory = build_packages.license_bundle("synthetic-target")
                self.assertEqual({p["name"] for p in inventory},
                                 {"vendored-parser", "build-helper", "registry-dep"})
                for package in inventory:
                    license_file = root / package["name"] / "LICENSE"
                    self.assertIn(license_file.read_text(), notices)
                    self.assertEqual(package["notices"][0]["sha256"],
                                     hashlib.sha256(license_file.read_bytes()).hexdigest())
                for name in ["awr-cli", "awr-mcp", "awr-core", "dev-only", "unused-vendor"]:
                    self.assertNotIn(f"Synthetic license for {name}\n", notices)
                notices, inventory = build_packages.license_bundle(
                    "synthetic-target", package_names=("awr-server",), features=("awr-server/tls",))
                self.assertEqual({package["name"] for package in inventory}, {"server-tls"})
                self.assertIn("Synthetic license for server-tls", notices)
                self.assertNotIn("Synthetic license for registry-dep", notices)
                self.assertNotIn("Synthetic license for dev-only", notices)
                build_packages.run.assert_called_with([
                    "cargo", "metadata", "--locked", "--format-version=1", "--filter-platform",
                    "synthetic-target", "--features", "awr-server/tls"])
                with self.assertRaises(KeyError):
                    build_packages.license_bundle("synthetic-target", package_names=("missing-package",))
                (root / "vendored-parser" / "LICENSE").unlink()
                with self.assertRaisesRegex(ValueError, "license text missing: vendored-parser"):
                    build_packages.license_bundle("synthetic-target")

    def version_reader_check(self, script, function, output):
        tree = ast.parse((ROOT / "scripts/release" / script).read_text())
        body = next(n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name == function)
        checks = [n for n in ast.walk(body) if isinstance(n, (ast.If, ast.Assert))
                  and "version" in ast.unparse(n.test)
                  and ("not in" in ast.unparse(n.test) or "result.stdout" in ast.unparse(n.test))]
        self.assertEqual(len(checks), 1, f"expected one version check in {script}")
        code = compile(ast.Module(body=checks, type_ignores=[]), script, "exec")
        exec(code, {"version": "0.7.0", "binary": Path("awr"), "name": "awr",
                    "run": lambda args: output, "versions": {"awr": output},
                    "result": SimpleNamespace(stdout=output, stderr="")})

    def test_version_identity_ac3_release_readers_accept_parenthesized_commits(self):
        for script, function in [("build_packages.py", "main"),
                                 ("build_host_bundle.py", "main"), ("smoke_install.py", "exercise")]:
            for output in ["awr 0.7.0 (abcdef12)\n", "awr-mcp 0.7.0 (abcdef12-dirty)\n"]:
                with self.subTest(script=script, output=output):
                    self.version_reader_check(script, function, output)

    def test_version_identity_ac3_release_readers_still_reject_another_version(self):
        for script, function in [("build_packages.py", "main"),
                                 ("build_host_bundle.py", "main"), ("smoke_install.py", "exercise")]:
            with self.subTest(script=script), self.assertRaises((ValueError, AssertionError)):
                self.version_reader_check(script, function, "awr 9.9.9 (abcdef12)\n")

    def test_version_identity_ac4_release_build_refuses_a_dirty_source_tree(self):
        import build_packages
        with patch.object(sys, "argv", ["build_packages.py", "--output", "unused-output"]), \
                patch.object(build_packages, "run", side_effect=["a" * 40, " M Cargo.toml"]):
            with self.assertRaisesRegex(ValueError, "commit the reviewed release inputs"):
                build_packages.main()

    def test_installed_catalog_requires_continuity_tools_and_unique_names(self):
        names = sorted(DOMAIN_TOOLS)
        self.assertEqual(validate_stdio_tools(list(reversed(names))), names)
        for invalid in [names[:-1], names + [names[0]],
                        names[:-1] + ["unrelated_tool"], [f"tool-{i}" for i in range(20)],
                        names + ["awr_projects_list"]]:
            with self.subTest(invalid=invalid), self.assertRaises(AssertionError):
                validate_stdio_tools(invalid)

    def test_packaged_docs_survive_repository_relocation(self):
        with tempfile.TemporaryDirectory() as tmp:
            package = Path(tmp)
            copy_contract_docs(package)
            installed = sorted(p.relative_to(package).as_posix() for p in package.rglob("*.md"))
            self.assertEqual(installed, [
                "docs/integrations/session-workflow.md",
                "docs/reference/cli-mcp-contract.md",
                "docs/reference/daily-work.md",
                "docs/reference/local-project-hub.md",
                "docs/reference/team-self-host-quickstart.md",
                "docs/reference/v1-capability-matrix.md",
            ])
            for rel in installed:
                self.assertEqual((package / rel).read_bytes(),
                                 (ROOT / "docs/dev" / Path(rel).relative_to("docs")).read_bytes())

    def test_stable_and_prerelease_version_mapping(self):
        for original, expected in {
            "0.2.0": "0.2.0", "0.3.0-dev": "0.3.0.dev0",
            "0.3.0-alpha.2": "0.3.0a2", "0.3.0-beta.3": "0.3.0b3", "0.3.0-rc.1": "0.3.0rc1",
        }.items():
            self.assertEqual(python_version(original), expected)
        for invalid in ["latest", "0.2", "0.2.0+dirty", "0.2.0-preview"]:
            with self.assertRaises(ValueError):
                python_version(invalid)

    def package_set(self, root, version):
        npm = root / "npm"
        npm.mkdir()
        artifacts = {}
        tag = "next" if "-" in version else "latest"
        for suffix in ["", "-darwin-arm64", "-darwin-x64", "-linux-x64-gnu", "-linux-arm64-gnu", "-win32-x64"]:
            path = npm / ("package" + suffix + ".tgz")
            metadata = json.dumps({"name": "@originoneai/awr" + suffix,
                                   "version": version, "publishConfig": {"tag": tag}}).encode()
            with tarfile.open(path, "w:gz") as archive:
                info = tarfile.TarInfo("package/package.json")
                info.size = len(metadata)
                archive.addfile(info, io.BytesIO(metadata))
            artifacts[path.name] = hashlib.sha256(path.read_bytes()).hexdigest()
        manifest = {"version": version, "channel": tag, "platforms": sorted(assemble_release.PLATFORMS), "artifacts": artifacts}
        (root / "release-manifest.json").write_text(json.dumps(manifest))
        return manifest

    def test_publish_stable_latest_and_prerelease_next_with_wrapper_last(self):
        for version, tag in [("0.3.1", "latest"), ("0.3.1-rc.1", "next")]:
            with self.subTest(version=version), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                self.package_set(root, version)
                with patch.object(sys, "argv", ["publish_npm.py", str(root)]), patch("publish_npm.subprocess.run") as run, redirect_stdout(io.StringIO()):
                    publish_npm.main()
                commands = [call.args[0] for call in run.call_args_list]
                self.assertEqual(len(commands), 6)
                self.assertTrue(all(c[c.index("--tag")+1] == tag for c in commands))
                self.assertEqual(Path(commands[-1][2]).name, "package.tgz")
                self.assertIn("package-darwin-x64.tgz", [Path(c[2]).name for c in commands[:-1]])

    def test_wrong_channel_and_tampered_archive_never_publish(self):
        for fault in ["channel", "artifact", "missing_intel", "missing_intel_platform"]:
            with self.subTest(fault=fault), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                manifest = self.package_set(root, "0.2.0")
                if fault == "channel":
                    manifest["channel"] = "next"
                    (root / "release-manifest.json").write_text(json.dumps(manifest))
                elif fault == "artifact":
                    with (root / "npm/package.tgz").open("ab") as stream:
                        stream.write(b"changed")
                else:
                    (root / "npm/package-darwin-x64.tgz").unlink()
                    if fault == "missing_intel_platform":
                        manifest["platforms"].remove("darwin-x64")
                        (root / "release-manifest.json").write_text(json.dumps(manifest))
                with patch.object(sys, "argv", ["publish_npm.py", str(root)]), patch("publish_npm.subprocess.run") as run:
                    with self.assertRaises(AssertionError):
                        publish_npm.main()
                    run.assert_not_called()

    def test_legacy_package_identity_is_rejected_before_any_publication(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            manifest = self.package_set(root, "0.7.0")
            path = root / "npm/package.tgz"
            metadata = json.dumps({"name": "@originoneai/agent-work-runtime",
                                   "version": "0.7.0", "publishConfig": {"tag": "latest"}}).encode()
            with tarfile.open(path, "w:gz") as archive:
                info = tarfile.TarInfo("package/package.json")
                info.size = len(metadata)
                archive.addfile(info, io.BytesIO(metadata))
            # A valid checksum alone must not authorize publishing the old identity.
            manifest["artifacts"][path.name] = hashlib.sha256(path.read_bytes()).hexdigest()
            (root / "release-manifest.json").write_text(json.dumps(manifest))
            with patch.object(sys, "argv", ["publish_npm.py", str(root)]), patch("publish_npm.subprocess.run") as run:
                with self.assertRaises(AssertionError):
                    publish_npm.main()
                run.assert_not_called()

    def assembled_inputs(self, root):
        source = "1" * 40
        for platform in sorted(assemble_release.PLATFORMS):
            base = root / platform
            (base / "publish").mkdir(parents=True)
            artifacts = {}
            for name, content in [(platform+".whl", platform.encode()), (platform+".tgz", platform.encode()), ("wrapper.tgz", b"same-wrapper")]:
                (base / "publish" / name).write_bytes(content)
                artifacts[name] = hashlib.sha256(content).hexdigest()
            manifest = {"platform": platform, "version": "0.2.0", "python_version": "0.2.0", "source_sha": source,
                        "source_tree_clean": True, "artifacts": artifacts, "local_project_hub": True}
            (base / "manifest.json").write_text(json.dumps(manifest))
            checks = {"version_and_help": True, "exit_code_and_stderr": True,
                      "unicode_space_project_init_and_status": True, "task_context_and_intake": True,
                      "mcp_stdio_tools": sorted(DOMAIN_TOOLS), "local_project_hub": True}
            receipt = {"source_sha": source, "platform": platform, "artifact_sha256": artifacts, "npm": checks, "python": checks}
            (base / "installation-checks.json").write_text(json.dumps(receipt))
        return source

    def test_assembly_requires_matching_installation_and_source_receipts(self):
        for fault in [None, "source", "installation", "bytes", "missing_intel", "intel_installation", "missing_tool", "duplicate_tool", "wrong_tool", "missing_hub_receipt", "inconsistent_hub"]:
            with self.subTest(fault=fault), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                source = self.assembled_inputs(root / "inputs")
                platform = root / "inputs/darwin-arm64"
                if fault == "missing_intel":
                    shutil.rmtree(root / "inputs/darwin-x64")
                elif fault == "intel_installation":
                    path = root / "inputs/darwin-x64/installation-checks.json"
                    data = json.loads(path.read_text())
                    data["npm"]["version_and_help"] = False
                    path.write_text(json.dumps(data))
                elif fault == "bytes":
                    (platform / "publish/darwin-arm64.whl").write_bytes(b"different")
                elif fault:
                    path = platform / ("manifest.json" if fault in ("source", "inconsistent_hub") else "installation-checks.json")
                    data = json.loads(path.read_text())
                    if fault == "source":
                        data["source_sha"] = "2" * 40
                    elif fault == "inconsistent_hub":
                        data["local_project_hub"] = False
                    elif fault == "missing_hub_receipt":
                        del data["python"]["local_project_hub"]
                    elif fault == "missing_tool":
                        data["python"]["mcp_stdio_tools"].remove("awr_session")
                    elif fault == "duplicate_tool":
                        data["python"]["mcp_stdio_tools"].append("awr_session")
                    elif fault == "wrong_tool":
                        data["python"]["mcp_stdio_tools"][0] = "unrelated_tool"
                    else:
                        data["python"]["task_context_and_intake"] = False
                    path.write_text(json.dumps(data))
                with patch.object(sys, "argv", ["assemble_release.py", str(root/"inputs"), "--output", str(root/"release"), "--expected-sha", source]), redirect_stdout(io.StringIO()):
                    if fault:
                        with self.assertRaises(AssertionError):
                            assemble_release.main()
                        self.assertFalse((root / "release").exists())
                    else:
                        assemble_release.main()
                        result = json.loads((root / "release/release-manifest.json").read_text())
                        self.assertEqual((result["version"], result["python_version"], result["channel"]), ("0.2.0", "0.2.0", "latest"))
                        self.assertEqual(len(result["artifacts"]), 11)
                        self.assertIn("darwin-x64", result["platforms"])

    def test_legacy_release_receipts_remain_usable_without_a_hub_declaration(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = self.assembled_inputs(root / "inputs")
            for platform in assemble_release.PLATFORMS:
                base = root / "inputs" / platform
                manifest = json.loads((base / "manifest.json").read_text())
                del manifest["local_project_hub"]
                (base / "manifest.json").write_text(json.dumps(manifest))
                receipt = json.loads((base / "installation-checks.json").read_text())
                for ecosystem in ("npm", "python"):
                    del receipt[ecosystem]["local_project_hub"]
                (base / "installation-checks.json").write_text(json.dumps(receipt))
            with patch.object(sys, "argv", ["assemble_release.py", str(root / "inputs"), "--output", str(root / "release"), "--expected-sha", source]), redirect_stdout(io.StringIO()):
                assemble_release.main()


class HostUpgradeSnapshots(unittest.TestCase):
    def fixture(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        base = Path(tmp.name).resolve()
        root = base / "project"
        (root / ".awr").mkdir(parents=True)
        (root / ".awr/project.toml").write_text("name = 'demo'\n")
        (root / "work.yaml").write_text("goals: []\n")
        (root / "GOAL.md").write_text("# Demo\n")
        program = base / "program"
        program.write_bytes(b"inert payload")
        return root, program, base / "snapshot"

    def test_wal_snapshot_is_standalone_after_process_exit(self):
        root, program, out = self.fixture()
        artifact = root / ".awr/artifacts/state.db-wal"
        artifact.parent.mkdir()
        artifact.write_bytes(b"unrelated artifact")
        source = root / ".awr/state.db"
        wal = root / ".awr/state.db-wal"
        with closing(sqlite3.connect(source, isolation_level=None)) as db:
            self.assertEqual(db.execute("PRAGMA journal_mode=WAL").fetchone(), ("wal",))
            db.execute("PRAGMA wal_autocheckpoint=0")
            db.execute("CREATE TABLE notes(body TEXT)")
            self.assertEqual(db.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone(), (0, 0, 0))
            main_bytes = source.read_bytes()
            db.execute("INSERT INTO notes VALUES ('committed')")
            wal_bytes = wal.read_bytes()
            self.assertTrue(wal_bytes)
            self.assertEqual(source.read_bytes(), main_bytes)

            # Only the snapshot process exits. The source writer remains idle and open.
            subprocess.run([sys.executable, "-B", "-c",
                            "from pathlib import Path\nimport sys\nfrom host_upgrade_drill import snapshot\n"
                            "snapshot(*map(Path, sys.argv[1:]))", root, program, out],
                           cwd=Path(drill.__file__).parent, check=True, timeout=30)
            self.assertEqual(source.read_bytes(), main_bytes)
            self.assertEqual(wal.read_bytes(), wal_bytes)
            self.assertEqual(db.execute("PRAGMA journal_mode").fetchone(), ("wal",))

        drill.verify_snapshot(out)
        runtime = out / "runtime"
        self.assertEqual((runtime / "artifacts/state.db-wal").read_bytes(), artifact.read_bytes())
        self.assertEqual(list(runtime.glob("state.db-*")), [])
        with closing(sqlite3.connect((runtime / "state.db").as_uri() + "?mode=ro", uri=True)) as saved:
            self.assertEqual(saved.execute("SELECT body FROM notes").fetchall(), [("committed",)])
        drill.verify_snapshot(out)

    def test_invalid_snapshot_rejected_before_runtime_move(self):
        for name in ("state.db", "project.toml", "extra", "state.db-wal", "state.db-shm", "state.db-journal"):
            with self.subTest(name=name):
                root, program, out = self.fixture()
                with closing(sqlite3.connect(root / ".awr/state.db")) as db:
                    db.execute("CREATE TABLE notes(body TEXT)")
                manifest = drill.snapshot(root, program, out)
                path = out / "runtime" / name
                key = str(path.relative_to(out))
                if name in ("state.db", "project.toml"):
                    path.unlink()
                    del manifest["files"][key]
                else:
                    path.touch()
                    if name != "extra":
                        # Even a matching digest cannot make an engine sidecar a backup file.
                        manifest["files"][key] = drill.digest(path)
                (out / "snapshot.json").write_text(json.dumps(manifest))
                retained = out.parent / "retained"
                sources = {p: drill.digest(root / p) for p in ("work.yaml", "GOAL.md")}
                with self.assertRaises(AssertionError):
                    drill.restore_fixture(root, out, retained, sources)
                self.assertFalse(retained.exists())
                self.assertTrue((root / ".awr/state.db").is_file())


if __name__ == "__main__":
    unittest.main()
