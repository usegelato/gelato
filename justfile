set shell := ["pwsh", "-NoProfile", "-Command"]

host := `(rustc -vV | Select-String '^host: (.+)').Matches[0].Groups[1].Value`

# Format all crates
fmt:
    cargo fmt --all

# Clippy on all targets, warnings are errors
lint:
    cargo lint

# Run all tests
test:
    cargo test --workspace

# Everything CI and the git hooks check
check:
    cargo fmt --all --check
    cargo lint
    cargo deny check
    cargo shear
    cargo test --workspace

# Line coverage of all tests; fails if the total or any file is below 80%
coverage:
    ./scripts/coverage.ps1

# HTML report of the last coverage run, showing which lines no test reaches
coverage-html:
    cargo llvm-cov report --html --open

# Unused dependencies (dead code itself fails `lint`)
shear:
    cargo shear

# Optimized local build (thin LTO, quick to rebuild) into target\release
release:
    cargo build --workspace --release

# Fully optimized build packaged as CI publishes it: target\artifacts\gelato-<target>.zip
dist target=host:
    cargo build --workspace --profile dist --target {{target}}
    New-Item -ItemType Directory -Force target/artifacts | Out-Null
    Compress-Archive -Force -Path target/{{target}}/dist/gelato.exe, target/{{target}}/dist/gelato-shim.exe, target/{{target}}/dist/gelato-shim-gui.exe -DestinationPath target/artifacts/gelato-{{target}}.zip
    "sha256 " + (Get-FileHash target/artifacts/gelato-{{target}}.zip).Hash.ToLower() + "  target/artifacts/gelato-{{target}}.zip"

# Install the git hooks
hooks:
    prek install --hook-type pre-commit --hook-type pre-push
