import unittest

from os_version import affected_platforms, names_distribution_version, starts_with_versioned_system

ENOUGH = """
Linux (Fedora 43)
Linux (Fedora-43)
Linux x86_64 (Fedora 43)
Linux x86_64, Fedora 43
Linux Wayland (Fedora 43)
Linux (x86_64, Debian sid)
Linux (Debian GNU/Linux 13)
Debian GNU/Linux 13
Debian trixie
Linux (CachyOS)
Linux — Fedora 43
Fedora KDE Plasma Desktop Edition 43
Windows (built and ran natively on Windows 11 x64).
Linux (Arch, Hyprland)
Arch Linux
Linux Mint 22
Linux (SteamOS 3.7)
Linux (Void)
Linux (Slackware 15.0)
Ubuntu (24.04)
Ubuntu 24.04 LTS
Pop!_OS 24.04
Rocky Linux 10
CentOS Stream 10
NixOS (unstable)
openSUSE Tumbleweed
Zorin OS 18.2.
Windows 11.
Windows 10 (19045)
Windows 11 x64
Windows x64 (Windows 11)
Windows (Windows 11 Pro 10.0.26300)
Windows (Microsoft Windows 11 Pro 26H2, x64)
Windows (build 26100)
Windows Server 2025
macOS 26
macOS Tahoe 26.1
macOS (v26.1)
macOS arm64 (26.1)
macOS (main built from source, macOS 26.7.4, Apple Silicon)
"""

TOO_LITTLE = """
Linux
Linux x86_64
Linux.
Linux (Fedora)
Linux (Ubuntu, X11 under Xvfb)
Linux (arch arm64)
Linux (kernel 6.17)
Linux (WSL 2)
Linux (rustc 1.99.1, x86_64)
Linux (Hyprland 0.52)
Linux (main at 0e56d07a)
Linux (main at 5980851)
Linux (not Fedora 43)
Linux (x86_64), 12 tests
Linux and macOS
Fedora kernel 6.17
Ubuntu on 2 screens
Windows
Windows x64
Windows 64-bit
Windows (x86_64 MSVC)
Windows (10 runs)
Windows (x64, 11 tests)
macOS
macOS 64-bit
macOS, 0.11.0 on Linux
Linux, nightly 0.12.0
macOS (Apple Silicon, M1)
macOS (M1 Pro, 32 GB RAM)
macOS (Apple Silicon, 16 GB)
macOS (12 tests passed)
my laptop
"""


class SystemVersionTests(unittest.TestCase):
    def test_a_system_with_its_version_is_enough(self):
        for line in ENOUGH.strip().splitlines():
            with self.subTest(line):
                self.assertTrue(starts_with_versioned_system(line))

    def test_a_system_without_its_version_is_too_little(self):
        for line in TOO_LITTLE.strip().splitlines():
            with self.subTest(line):
                self.assertFalse(starts_with_versioned_system(line))

    def test_the_next_line_does_not_count(self):
        for text in ("Linux\n\nFedora 43 was not tested", "macOS\n\n12 tests passed", "Fedora\n5 passed"):
            self.assertFalse(starts_with_versioned_system(text), text)

    def test_triage_reads_the_form_and_the_client_block_of_the_app(self):
        for line in (
            "Linux Slackware 15.0, XFCE, X11",
            "- OS: Linux (Red Hat Enterprise Linux 10.1), x86_64",
            "- OS: Linux (Oracle Linux Server 10.1), x86_64",
            "- OS: Linux (Fedora Asahi Remix 43), aarch64",
            "- OS: Linux (Debian forky), x86_64",
        ):
            self.assertTrue(names_distribution_version(line), line)
        for line in ("Linux, XFCE, X11", "- OS: linux (x86_64)", "It broke on Linux after update 3", "Linux nvidia 580.1", "Linux Wayland 1.24"):
            self.assertFalse(names_distribution_version(line), line)


class AffectsTests(unittest.TestCase):
    def test_the_line_names_the_systems(self):
        for line, expected in (
            ("Affects: all", ["linux", "windows", "macos"]),
            ("**Affects:** Windows only.", ["windows"]),
            ("- Affects: macOS and Linux", ["linux", "macos"]),
            ("Affects: `Linux`, Windows, and macOS", ["linux", "windows", "macos"]),
            ("Affects: none", []),
        ):
            self.assertEqual(affected_platforms(f"Text\r\n{line}\r\nmore".replace("\r\n", "\n")), expected, line)

    def test_anything_else_is_no_answer(self):
        for text in ("", "Affects: PLATFORMS", "Affects: not Linux", "This affects: Linux", "<!-- Affects: all -->", "Affects: Linux users"):
            self.assertIsNone(affected_platforms(text), text)

    def test_windows_line_ends(self):
        self.assertEqual(affected_platforms("a\r\nAffects: macOS\r\nb"), ["macos"])


if __name__ == "__main__":
    unittest.main()
