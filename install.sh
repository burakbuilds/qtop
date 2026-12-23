#!/bin/sh
# Installs the latest qtop release on macOS or Linux.
# Set QTOP_INSTALL_DIR to choose the folder.
set -eu

fail() {
    echo "qtop: $1" >&2
    exit 1
}

on_path() {
    case ":$PATH:" in
        *":$1:"*) return 0 ;;
        *) return 1 ;;
    esac
}

main() {
    case "$(uname -s)" in
        Darwin) os=macos ;;
        Linux) os=linux ;;
        *) fail "this script supports macOS and Linux only" ;;
    esac
    case "$(uname -m)" in
        arm64 | aarch64) arch=arm64 ;;
        x86_64 | amd64) arch=x64 ;;
        *) fail "there is no build for $(uname -m)" ;;
    esac
    # A shell under Rosetta reports x86_64 on Apple silicon.
    if [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || true)" = 1 ]; then
        arch=arm64
    fi

    if [ -n "${QTOP_INSTALL_DIR:-}" ]; then
        dir=$QTOP_INSTALL_DIR
    elif ! on_path "$HOME/.local/bin" && on_path /usr/local/bin && [ -w /usr/local/bin ]; then
        dir=/usr/local/bin
    else
        dir=$HOME/.local/bin
    fi

    file=qtop-$os-$arch.tar.gz
    url=https://github.com/burakbuilds/qtop/releases
    # Releases after 0.1.2 need Apple silicon and macOS 15.
    if [ "$os-$arch" = macos-arm64 ] && [ "$(sw_vers -productVersion | cut -d. -f1)" -ge 15 ]; then
        url=$url/latest/download
    else
        echo "This computer gets qtop 0.1.2, the last release for it"
        url=$url/download/v0.1.2
    fi
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT

    echo "Downloading $file"
    curl -fsSL -o "$tmp/$file" "$url/$file" || fail "the download failed"
    curl -fsSL -o "$tmp/SHA256SUMS" "$url/SHA256SUMS" || fail "the download failed"

    if command -v sha256sum >/dev/null 2>&1; then
        sum=$(sha256sum "$tmp/$file")
    else
        sum=$(shasum -a 256 "$tmp/$file")
    fi
    grep -q "^${sum%% *}  $file\$" "$tmp/SHA256SUMS" || fail "the checksum does not match"

    tar xzf "$tmp/$file" -C "$tmp" qtop
    mkdir -p "$dir"
    # Replace by rename, so an update works while qtop is running.
    cp "$tmp/qtop" "$dir/.qtop.new"
    chmod 755 "$dir/.qtop.new"
    mv -f "$dir/.qtop.new" "$dir/qtop"

    echo "Installed $("$dir/qtop" --version) to $dir/qtop"
    if on_path "$dir"; then
        echo "Run: qtop"
        return
    fi
    case "${SHELL:-}" in
        */zsh) rc="$HOME/.zshrc" ;;
        */bash) if [ "$os" = macos ]; then rc="$HOME/.bash_profile"; else rc="$HOME/.bashrc"; fi ;;
        *) rc="$HOME/.profile" ;;
    esac
    echo "$dir is not on your PATH. Add it, then open a new terminal:"
    echo "  echo 'export PATH=\"$dir:\$PATH\"' >> $rc"
}

main
