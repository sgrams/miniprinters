# Contributing to miniprinters

Contributions are welcome — especially support for additional BLE thermal pocket printers, dithering improvements, and WebUI refinements.

## Development Workflow

1. Fork the repository and create a feature branch.
2. Follow [Conventional Commits](https://www.conventionalcommits.org/) for commit messages (e.g. `feat(protocol): ...`, `fix(web): ...`, `docs: ...`).
3. Ensure all checks pass before opening a pull request:
   ```bash
   cargo fmt -- --check
   cargo clippy --all-targets -- -D warnings
   cargo test
   ```

## Adding a New Printer Protocol

1. Add a new module under `src/protocol/<printer>.rs` with packet builders, parsers, and unit tests.
2. Register service/name detection and transport dispatch in `src/ble.rs`.
3. Document the supported hardware model, BLE service UUIDs, and any model-specific flags in `README.md`.

## License

By contributing to this project, you agree that your contributions will be licensed under the [BSD-2-Clause-Patent](LICENSE) license.
