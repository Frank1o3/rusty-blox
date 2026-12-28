# Shared Zword MCP

The repository-local launcher serves one Zword MCP instance over Streamable
HTTP on loopback. Its analysis store, bearer token, and import staging folder
live in ignored `.zword/`. It runs as a transient systemd user unit with memory
delegation for Zword's analysis workers.

```sh
./scripts/zword-mcp.sh start
./scripts/zword-mcp.sh status
./scripts/zword-mcp.sh stop
```

The endpoint is `http://127.0.0.1:8765/mcp`. The server requires the bearer
token in `.zword/http.token` on every request. That file is mode `0600`; the
Codex configuration has a private copy in its authorization header. Restart
Codex after adding or changing MCP configuration so the server is discovered.
Use `journalctl --user -u zword-mcp-rustyblox.service` to inspect server logs.

Only files under `.zword/import/` and the Roblox runtime's `lib/x86_64/`
directory are exposed to MCP clients. The second root is limited to that
runtime library directory so Zword can inspect `libroblox.so` without copying
its 119 MB contents or exposing the rest of app data. Put other binaries you
want analyzed in `.zword/import/`. Zword analyzes binaries; use the normal
workspace file tools for Rust source.

Common MCP calls:

1. `import_artifact` with `{"path":"libroblox.so"}` and save the returned
   `binary_id`.
2. `find_string` with that `binary_id` and a string such as
   `Unexpected key in JSON for NotificationType::LAUNCH_GAME`.
3. Use `xrefs`, `function_at`, or `decompile` with the returned address to
   inspect the parser and its call sites.

The listener binds only to `127.0.0.1`; do not expose it through a proxy or
forward its port. Every process with the bearer token shares the same store and
can read every file in the import folder.
