#!/usr/bin/env python3
"""Cross-language integration test for the mixed-language project."""

import json
import subprocess
import sys
import tempfile
from pathlib import Path


def run_command(cmd: list[str], cwd: Path) -> subprocess.CompletedProcess:
    """Run a command and return the result."""
    print(f"Running: {' '.join(cmd)}")
    return subprocess.run(cmd, cwd=cwd, capture_output=True, text=True)


def test_rust_build(project_root: Path) -> bool:
    """Test that Rust components build successfully."""
    print("\n=== Testing Rust Build ===")
    result = run_command(["cargo", "build", "--release"], project_root)
    if result.returncode != 0:
        print(f"Rust build failed:\n{result.stderr}")
        return False
    print("Rust build successful")
    return True


def test_python_imports(project_root: Path) -> bool:
    """Test that Python components can be imported."""
    print("\n=== Testing Python Imports ===")
    python_src = project_root / "src" / "python"
    result = run_command([sys.executable, "-c", "import mixed_python; print('Import OK')"], python_src)
    if result.returncode != 0:
        print(f"Python import failed:\n{result.stderr}")
        return False
    print("Python imports successful")
    return True


def test_js_typecheck(project_root: Path) -> bool:
    """Test that TypeScript compiles without errors."""
    print("\n=== Testing TypeScript Type Check ===")
    result = run_command(["npx", "tsc", "--noEmit"], project_root)
    if result.returncode != 0:
        print(f"TypeScript check failed:\n{result.stderr}")
        return False
    print("TypeScript check successful")
    return True


def test_cross_language_data_flow(project_root: Path) -> bool:
    """Test data flowing between languages."""
    print("\n=== Testing Cross-Language Data Flow ===")

    # Create test data
    test_records = [
        {
            "id": "test-1",
            "source": "rust",
            "payload": {"value": 42, "origin": "core"},
            "metadata": {"lang": "rust"},
            "timestamp": 1234567890,
        },
        {
            "id": "test-2",
            "source": "python",
            "payload": {"message": "hello", "from": "api"},
            "metadata": {"lang": "python"},
            "timestamp": 1234567891,
        },
        {
            "id": "test-3",
            "source": "js",
            "payload": {"action": "click", "element": "button"},
            "metadata": {"lang": "javascript"},
            "timestamp": 1234567892,
        },
    ]

    with tempfile.NamedTemporaryFile(mode='w', suffix='.json', delete=False) as f:
        json.dump(test_records, f)
        input_file = Path(f.name)

    with tempfile.NamedTemporaryFile(suffix='.json', delete=False) as f:
        output_file = Path(f.name)

    try:
        # Test Rust CLI processing
        rust_cli = project_root / "target" / "release" / "mixed-cli"
        if not rust_cli.exists():
            rust_cli = project_root / "target" / "debug" / "mixed-cli"

        if rust_cli.exists():
            result = run_command([
                str(rust_cli),
                "process",
                "--input", str(input_file),
                "--output", str(output_file),
                "--workers", "2",
                "--batch-size", "2",
            ], project_root)

            if result.returncode != 0:
                print(f"Rust CLI processing failed:\n{result.stderr}")
                return False

            # Verify output
            with open(output_file) as f:
                output = json.load(f)

            if output.get("processed_count") != 3:
                print(f"Expected 3 processed records, got {output.get('processed_count')}")
                return False

            print("Cross-language data flow test passed")
            return True
        else:
            print("Rust CLI binary not found, skipping CLI test")
            return True

    finally:
        input_file.unlink(missing_ok=True)
        output_file.unlink(missing_ok=True)


def main() -> int:
    project_root = Path(__file__).parent.parent

    print(f"Testing mixed-language project at: {project_root}")

    all_passed = True
    all_passed &= test_rust_build(project_root)
    all_passed &= test_python_imports(project_root)
    all_passed &= test_js_typecheck(project_root)
    all_passed &= test_cross_language_data_flow(project_root)

    if all_passed:
        print("\n=== ALL TESTS PASSED ===")
        return 0
    else:
        print("\n=== SOME TESTS FAILED ===")
        return 1


if __name__ == "__main__":
    sys.exit(main())