#!/usr/bin/env bash
set -euo pipefail

# curl --retry skips HTTP 403 unless --retry-all-errors.
# GITHUB_TOKEN is attached only to ballast URLs.
real_curl=$(command -v curl)
wrap=$(mktemp -d)
trap 'rm -rf "$wrap"' EXIT
cat >"$wrap/curl" <<EOF
#!/usr/bin/env bash
args=()
if [[ -n \${GITHUB_TOKEN:-} && " \$* " != *" Authorization:"* ]]; then
  for a in "\$@"; do
    case \$a in
      https://*.ballast.dev/*|https://ballast.dev/*|https://github.com/ballast-dev/*|https://api.github.com/repos/ballast-dev/*)
        args+=(-H "Authorization: Bearer \$GITHUB_TOKEN")
        break
        ;;
    esac
  done
fi
exec "$real_curl" -fsSL -A sinkd --retry 8 --retry-delay 2 --retry-max-time 90 --retry-all-errors "\${args[@]}" "\$@"
EOF
chmod +x "$wrap/curl"
export PATH="$wrap:$PATH"

curl "https://github.com/casey/just/releases/download/1.60.0/just-1.60.0-$(uname -m)-unknown-linux-musl.tar.gz" |
    tar -xz -C /usr/local/bin just

arch=$(uname -m | sed 's/x86_64/amd64/;s/aarch64/arm64/')
curl -o /usr/local/bin/bump "https://github.com/krakjn/bump/releases/download/v9.3.1/bump-linux-${arch}"
chmod 755 /usr/local/bin/bump

curl https://reflect.ballast.dev/install.sh | REFLECT_VERSION=0.5.0 sh
