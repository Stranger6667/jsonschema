"""Build and test a reverse dependency against a `jsonschema` checkout."""

import argparse
import json
import pathlib
import re
import subprocess
import sys
import tomllib

HERE = pathlib.Path(__file__).parent
# Crates this repository publishes that dependents may require directly.
PUBLISHED = {"jsonschema": "crates/jsonschema", "referencing": "crates/jsonschema-referencing"}


def load_crates():
    return {entry["name"]: entry for entry in tomllib.loads((HERE / "crates.toml").read_text())["crate"]}


def fetch(crate, destination):
    destination.mkdir(parents=True, exist_ok=True)
    git = ["git", "-C", str(destination)]
    subprocess.run([*git, "init", "-q"], check=True)
    subprocess.run([*git, "fetch", "-q", "--depth", "1", crate["repository"], crate["commit"]], check=True)
    subprocess.run([*git, "checkout", "-q", "FETCH_HEAD"], check=True)


def rewrite_requirement(text, name, requirement):
    key = re.escape(name)
    version = re.compile(r'version\s*=\s*"[^"]*"')
    # `jsonschema = "0.61"` and `jsonschema = { version = "0.61", ... }`
    inline = re.compile(rf'^(\s*{key}\s*=\s*)("[^"]*"|\{{[^}}\n]*\}})', re.MULTILINE)
    # `jsonschema.version = "0.61"`
    dotted = re.compile(rf'^(\s*{key}\.version\s*=\s*)"[^"]*"', re.MULTILINE)
    # `[dependencies.jsonschema]`, `[workspace.dependencies.jsonschema]`,
    # `[target.'cfg(unix)'.dev-dependencies.jsonschema]`, followed by `version = "0.61"`
    table = re.compile(
        rf"^(\[(?:workspace\.|target\.(?:'[^']*'|\"[^\"]*\"|[\w.\-]+)\.)?(?:dev-|build-)?dependencies\.{key}\]\n"
        rf'(?:(?!\[).*\n)*?)version\s*=\s*"[^"]*"',
        re.MULTILINE,
    )

    def fix_inline(match):
        head, value = match.groups()
        if value.startswith('"'):
            return f'{head}"{requirement}"'
        if version.search(value):
            return head + version.sub(f'version = "{requirement}"', value)
        if re.search(r"\b(workspace|path|git)\s*=", value):
            return match.group(0)
        return head + value.replace("{", f'{{ version = "{requirement}",', 1)

    text = inline.sub(fix_inline, text)
    text = dotted.sub(lambda m: f'{m[1]}"{requirement}"', text)
    return table.sub(lambda m: f'{m[1]}version = "{requirement}"', text)


def run(arguments):
    crate = load_crates()[arguments.crate]
    root, checkout = arguments.workdir.resolve(), arguments.checkout.resolve()
    if not root.exists():
        fetch(crate, root)
    # `[patch]` applies only when the patched version satisfies the requirement, so every
    # requirement is pinned to the checkout's version.
    for manifest in root.rglob("Cargo.toml"):
        text = new = manifest.read_text()
        for name, path in PUBLISHED.items():
            version = tomllib.loads((checkout / path / "Cargo.toml").read_text())["package"]["version"]
            new = rewrite_requirement(new, name, f"={version}")
        if new != text:
            manifest.write_text(new)
    for toolchain in ("rust-toolchain", "rust-toolchain.toml"):
        (root / toolchain).unlink(missing_ok=True)

    patches = []
    for name, path in PUBLISHED.items():
        patches += ["--config", f'patch.crates-io.{name}.path="{checkout / path}"']
    features = ["--features", ",".join(crate["features"])] if crate.get("features") else []
    # Cargo reads `.cargo/config.toml` from the working directory up, as in the crate's own CI.
    directory = root / crate["path"]

    tree = subprocess.run(
        ["cargo", "tree", *features, *patches, "-e", "normal,dev,build", "--target", "all", "--prefix", "none"],
        cwd=directory,
        capture_output=True,
        text=True,
        check=True,
    )
    copies = {line.removesuffix(" (*)") for line in tree.stdout.splitlines() if line.split(" ")[0] in PUBLISHED}
    # A copy from the registry means the rewrite missed a requirement and that part tests nothing.
    if not any(line.startswith("jsonschema ") for line in copies) or any(str(checkout) not in line for line in copies):
        sys.exit(f"`jsonschema` does not resolve to {checkout} only: {sorted(copies)}")

    skips = [argument for name in crate.get("skip_tests", []) for argument in ("--skip", name)]
    command = ["cargo", "test", *features, *patches, "--no-fail-fast", "--", *skips]
    print(f"$ {' '.join(command)}", flush=True)
    return subprocess.run(command, cwd=directory, check=False).returncode


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(required=True)

    matrix = commands.add_parser("matrix", help="print crate names as a JSON list")
    matrix.set_defaults(handler=lambda _: print(json.dumps(sorted(load_crates()))))

    run_command = commands.add_parser("run", help="build and test one crate")
    run_command.add_argument("crate")
    run_command.add_argument("--checkout", type=pathlib.Path, required=True, help="`jsonschema` repository checkout")
    run_command.add_argument("--workdir", type=pathlib.Path, required=True, help="where to clone the crate")
    run_command.set_defaults(handler=run)

    arguments = parser.parse_args()
    return arguments.handler(arguments)


if __name__ == "__main__":
    sys.exit(main())
