#!/bin/sh
cd "$(dirname "$0")" || exit 1
work=$(mktemp -d) || exit 1
trap 'rm -rf "$work"' EXIT

check() {
    name=$1
    shift
    {
        if "$@" >"$work/$name.log" 2>&1; then
            echo "ok      $name"
        else
            echo "FAILED  $name"
            cat "$work/$name.log"
            touch "$work/failed"
        fi
    } &
}

cargo build --quiet --bins --examples || exit 1
target/debug/rxk plugin build "$work/rxk.rbxmx" >/dev/null || exit 1
target/debug/rxk plugin build "$work/Again.rbxmx" >/dev/null || exit 1

check plugin-build-is-reproducible cmp "$work/rxk.rbxmx" "$work/Again.rbxmx"
check rustfmt cargo fmt --check
check stylua stylua --check plugin
check selene selene plugin/src
check plugin-unit lune run plugin/tests/unit "$work/rxk.rbxmx"
check plugin-end-to-end lune run plugin/tests/e2e "$work/end to end"
check rust-tests cargo test --quiet
wait
check clippy cargo clippy --quiet --all-targets -- --deny warnings
wait
[ ! -e "$work/failed" ]
