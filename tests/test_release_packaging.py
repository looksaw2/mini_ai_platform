import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
PACKAGER = ROOT / ".github/scripts/package_platform_release.py"


class PlatformReleasePackaging(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        self.binary_dir = self.root / "bin"
        self.release_dir = self.root / "release"
        self.binary_dir.mkdir()

    def tearDown(self):
        self.temp.cleanup()

    def add_binary(self, name):
        (self.binary_dir / name).write_bytes(b"release-test-binary")

    def package(self, platform):
        return subprocess.run(
            [
                sys.executable, str(PACKAGER),
                "--tag", "v1.2.3",
                "--platform", platform,
                "--binary-dir", str(self.binary_dir),
                "--output-dir", str(self.release_dir),
            ],
            capture_output=True, text=True,
        )

    def test_linux_package_contains_api_config_and_cli(self):
        self.add_binary("mini_ai_platform")
        self.add_binary("mini-ai")

        result = self.package("linux-x86_64")

        self.assertEqual(result.returncode, 0, result.stderr)
        api_archive = self.release_dir / "mini-ai-platform-v1.2.3-linux-x86_64.tar.gz"
        cli_archive = self.release_dir / "mini-ai-platform-v1.2.3-cli-linux-x86_64.tar.gz"
        with tarfile.open(api_archive) as archive:
            self.assertEqual(set(archive.getnames()), {"mini_ai_platform", ".env.example", "README.md"})
        with tarfile.open(cli_archive) as archive:
            self.assertEqual(archive.getnames(), ["mini-ai"])

    def test_windows_package_uses_executables_and_zip_archives(self):
        self.add_binary("mini_ai_platform.exe")
        self.add_binary("mini-ai.exe")

        result = self.package("windows-x86_64")

        self.assertEqual(result.returncode, 0, result.stderr)
        api_archive = self.release_dir / "mini-ai-platform-v1.2.3-windows-x86_64.zip"
        cli_archive = self.release_dir / "mini-ai-platform-v1.2.3-cli-windows-x86_64.zip"
        with zipfile.ZipFile(api_archive) as archive:
            self.assertEqual(set(archive.namelist()), {"mini_ai_platform.exe", ".env.example", "README.md"})
        with zipfile.ZipFile(cli_archive) as archive:
            self.assertEqual(archive.namelist(), ["mini-ai.exe"])

    def test_macos_arm_package_uses_architecture_in_asset_name(self):
        self.add_binary("mini_ai_platform")
        self.add_binary("mini-ai")

        result = self.package("macos-aarch64")

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue((self.release_dir / "mini-ai-platform-v1.2.3-macos-aarch64.tar.gz").is_file())
        self.assertTrue((self.release_dir / "mini-ai-platform-v1.2.3-cli-macos-aarch64.tar.gz").is_file())

    def test_missing_binary_fails_before_creating_archives(self):
        self.add_binary("mini_ai_platform")

        result = self.package("linux-x86_64")

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("mini-ai", result.stderr)
        self.assertFalse(self.release_dir.exists())


if __name__ == "__main__":
    unittest.main()
