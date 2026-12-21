# Blazar for Zed

Drop the snippet below into `~/.config/zed/settings.json` after installing `blazar` on your `PATH` (`cargo install --path tools/blazar --locked`):

```json
{
  "file_types": {
    "Rust": ["blz"]
  },
  "lsp": {
    "blazar-lsp": {
      "binary": {
        "path": "blazar",
        "arguments": ["lsp"]
      }
    }
  },
  "languages": {
    "Blazar": {
      "language_servers": ["blazar-lsp"],
      "formatter": {
        "external": {
          "command": "blazar",
          "arguments": ["fmt", "--stdin"]
        }
      },
      "format_on_save": "on"
    }
  }
}
```

The language metadata in `languages/blazar/config.toml` can also be used directly as a local Zed dev extension.
