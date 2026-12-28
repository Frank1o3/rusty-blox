#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
state_dir="$repo_root/.zword"
store_dir="$state_dir/store"
import_dir="$state_dir/import"
roblox_lib_dir="/home/franklin/.local/share/rusty-blox/roblox/lib/x86_64"
token_file="$state_dir/http.token"
listen_addr="127.0.0.1:8765"
unit_name="zword-mcp-rustyblox.service"
server_bin="/usr/bin/zword-mcp"

mkdir -p "$store_dir" "$import_dir"
chmod 700 "$state_dir" "$store_dir" "$import_dir"
if [[ ! -s "$token_file" ]]; then
    token_tmp="$token_file.tmp.$$"
    umask 077
    python3 -c 'import secrets; print(secrets.token_hex(32))' > "$token_tmp"
    mv "$token_tmp" "$token_file"
fi
chmod 600 "$token_file"

server_args=(
    --listen "$listen_addr"
    --store "$store_dir"
    --import-root "$import_dir"
    --import-root "$roblox_lib_dir"
    --tools compact
    --structured-content
    --http-token-file "$token_file"
)

case "${1:-start}" in
    start)
        if systemctl --user is-active --quiet "$unit_name"; then
            printf 'Zword MCP is already running at http://%s/mcp\n' "$listen_addr"
            exit 0
        fi
        if command -v ss >/dev/null 2>&1 && ss -ltnH "sport = :8765" | grep -q .; then
            printf 'Port 8765 is already in use; refusing to start another server.\n' >&2
            exit 1
        fi
        systemd-run --user --collect --unit="$unit_name" \
            --property=Delegate=memory \
            --property=Restart=on-failure \
            --property=RestartSec=2s \
            "$server_bin" "${server_args[@]}"
        for _ in {1..30}; do
            if systemctl --user is-active --quiet "$unit_name"; then
                printf 'Zword MCP is running at http://%s/mcp\n' "$listen_addr"
                exit 0
            fi
            sleep 0.1
        done
        printf 'Zword MCP did not open %s; inspect journalctl --user -u %s\n' "$listen_addr" "$unit_name" >&2
        exit 1
        ;;
    stop)
        if ! systemctl --user is-active --quiet "$unit_name"; then
            printf 'Zword MCP is not running.\n'
            exit 0
        fi
        systemctl --user stop "$unit_name"
        printf 'Zword MCP stopped.\n'
        ;;
    status)
        if systemctl --user is-active --quiet "$unit_name"; then
            printf 'Zword MCP is running at http://%s/mcp\n' "$listen_addr"
        else
            printf 'Zword MCP is not running.\n'
            exit 1
        fi
        ;;
    foreground)
        exec "$server_bin" "${server_args[@]}"
        ;;
    *)
        printf 'Usage: %s [start|stop|status|foreground]\n' "$0" >&2
        exit 2
        ;;
esac
