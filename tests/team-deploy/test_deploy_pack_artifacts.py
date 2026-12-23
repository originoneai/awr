"""Lightweight artifact checks for AWR-TMCP-041."""

from __future__ import annotations

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CHECK = ROOT / "scripts" / "team-deploy" / "check_deploy_pack.py"


class DeployPackArtifactsTest(unittest.TestCase):
    def test_check_deploy_pack_passes(self) -> None:
        proc = subprocess.run(
            [sys.executable, str(CHECK)],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(
            proc.returncode,
            0,
            msg=f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}",
        )
        self.assertIn("deploy pack OK", proc.stdout)

    def test_two_client_configs_exist(self) -> None:
        clients = ROOT / "examples" / "team-mcp-deploy" / "clients"
        self.assertTrue((clients / "codex_cli.mcp.toml.example").is_file())
        self.assertTrue((clients / "claude_code.mcp.json.example").is_file())

    def test_ops_scripts_exist(self) -> None:
        scripts = ROOT / "scripts" / "team-deploy"
        for name in ("migrate.sh", "first-admin.sh", "backup.sh", "version-check.sh", "quickstart.sh"):
            self.assertTrue((scripts / name).is_file(), msg=name)

    def test_quickstart_check_and_dry_run_work_without_docker(self) -> None:
        quickstart = ROOT / "scripts" / "team-deploy" / "quickstart.sh"
        check_proc = subprocess.run(
            ["bash", str(quickstart), "--check"],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(
            check_proc.returncode,
            0,
            msg=f"stdout:\n{check_proc.stdout}\nstderr:\n{check_proc.stderr}",
        )
        self.assertIn("Quickstart check OK", check_proc.stdout)

        with tempfile.TemporaryDirectory() as tmp:
            env_path = Path(tmp) / ".env.local"
            state_dir = Path(tmp) / "state"
            dry_proc = subprocess.run(
                [
                    "bash",
                    str(quickstart),
                    "--dry-run",
                    "--env-file",
                    str(env_path),
                    "--state-dir",
                    str(state_dir),
                    "--project-key",
                    "alpha",
                ],
                cwd=ROOT,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(
                dry_proc.returncode,
                0,
                msg=f"stdout:\n{dry_proc.stdout}\nstderr:\n{dry_proc.stderr}",
            )
            self.assertIn("Dry-run preview", dry_proc.stdout)
            self.assertIn("awr team join", dry_proc.stdout)
            self.assertIn("/v1/projects/alpha/mcp", dry_proc.stdout)
            self.assertFalse(env_path.exists(), msg="--dry-run must not write .env.local")
            self.assertFalse(state_dir.exists(), msg="--dry-run must not create state dir")


if __name__ == "__main__":
    unittest.main()
