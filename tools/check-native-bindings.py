"""Run the address-ledger unit tests with a current Rust compiler."""

import argparse
import json
import os
import subprocess
import tempfile
from pathlib import Path


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="Checkout of the hardware RT source branch")
    args = parser.parse_args()
    module = (args.source / "crates/victory-gpu/src/dxr/native_bindings.rs").resolve()
    if not module.is_file():
        parser.error("the checkout does not contain the hardware RT ledger")

    with tempfile.TemporaryDirectory(prefix="native-bindings-test-") as work:
        root = Path(work)
        harness = root / "harness.rs"
        exe = root / ("ledger-tests.exe" if os.name == "nt" else "ledger-tests")
        module_path = json.dumps(module.as_posix(), ensure_ascii=False)
        harness.write_text(f"#[path = {module_path}]\nmod native_bindings;\n", encoding="utf-8")
        subprocess.run(["rustc", "--edition=2024", "--test", str(harness), "-o", str(exe)], check=True)
        subprocess.run([str(exe)], check=True)


if __name__ == "__main__":
    main()
