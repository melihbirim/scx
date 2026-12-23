"""Builds the Rust C library (scx-capi) with cargo and puts it inside the package.

The wheel is platform-specific (it carries a native library) but not Python-version-specific:
the library is loaded with ctypes, so one wheel per OS/architecture serves every Python 3.
"""
import os
import shutil
import subprocess
import sys
from pathlib import Path

from setuptools import setup
from setuptools.command.build_py import build_py
from setuptools.dist import Distribution

HERE = Path(__file__).resolve().parent
WORKSPACE = HERE.parent
LIB = {"darwin": "libscx.dylib", "win32": "scx.dll"}.get(sys.platform, "libscx.so")


def cargo_target():
    """Rust target for a cross build: SCX_CARGO_TARGET, or on macOS the arch cibuildwheel asks
    for in ARCHFLAGS (e.g. x86_64 wheels built on an arm64 runner). None = the host."""
    if os.environ.get("SCX_CARGO_TARGET"):
        return os.environ["SCX_CARGO_TARGET"]
    if sys.platform == "darwin":
        flags = os.environ.get("ARCHFLAGS", "")
        if "-arch x86_64" in flags and "arm64" not in flags:
            return "x86_64-apple-darwin"
        if "-arch arm64" in flags and "x86_64" not in flags:
            return "aarch64-apple-darwin"
    return None


class BuildWithCargo(build_py):
    def run(self):
        prebuilt = os.environ.get("SCX_LIB")  # path to an already built library, skips cargo
        if prebuilt:
            src = Path(prebuilt)
        else:
            target = cargo_target()
            cmd = ["cargo", "build", "--release", "-p", "scx-capi"] + (["--target", target] if target else [])
            subprocess.check_call(cmd, cwd=WORKSPACE)
            src = WORKSPACE / "target" / (target or "") / "release" / LIB
        shutil.copy2(src, HERE / "scx" / LIB)
        super().run()


class BinaryDistribution(Distribution):
    def has_ext_modules(self):
        return True


try:
    from wheel.bdist_wheel import bdist_wheel

    class PlatformWheel(bdist_wheel):
        def get_tag(self):
            _, _, plat = super().get_tag()
            return "py3", "none", plat

    extra = {"bdist_wheel": PlatformWheel}
except ImportError:
    extra = {}

setup(cmdclass={"build_py": BuildWithCargo, **extra}, distclass=BinaryDistribution)
