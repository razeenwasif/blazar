# Blazar for VS Code & Cursor

Zero-dependency language extension providing syntax highlighting, Relativistic Blazar Jet file icons, `blazar fmt`, and live `blazar lsp` diagnostics, hover, go-to-definition, and completions for `.blz` files.

## Install Locally

1. Build & install the `blazar` binary on your `PATH`:
   ```bash
   cargo install --path tools/blazar --locked
   ```
2. Symlink this folder into your extensions directory:
   ```bash
   # VS Code
   ln -s "$(pwd)/tools/blazar/editors/vscode" ~/.vscode/extensions/baryon.blazar-lang-0.1.0
   # Cursor
   ln -s "$(pwd)/tools/blazar/editors/vscode" ~/.cursor/extensions/baryon.blazar-lang-0.1.0
   ```
3. Reload the editor window (`Developer: Reload Window`).
4. Optional: set `"blazar.serverPath"` in Settings if `blazar` is not on your default `PATH`.
