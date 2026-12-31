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
cargo test --quiet --no-run || exit 1
target/debug/rxk plugin build "$work/rxk.rbxmx" >/dev/null || exit 1
target/debug/rxk plugin build "$work/Again.rbxmx" >/dev/null || exit 1

check plugin-build-is-reproducible cmp "$work/rxk.rbxmx" "$work/Again.rbxmx"
check rustfmt cargo fmt --check
check stylua stylua --check plugin
check selene selene plugin/src
check plugin-unit lune run plugin/tests/unit "$work/rxk.rbxmx"
check plugin-end-to-end lune run plugin/tests/e2e "$work/end to end"
check plugin-two-places lune run plugin/tests/places "$work/two places"
check rust-unit cargo test --quiet --lib --bins --examples
check rust-agents cargo test --quiet --test it agents::
check rust-recovery cargo test --quiet --test it recovery::
check rust-scale cargo test --quiet --test it scale::
check rojo-agrees cargo test --quiet --test it -- --ignored rojo::
check rust-rest cargo test --quiet --test it -- --skip agents:: --skip recovery:: --skip scale::
wait
check clippy cargo clippy --quiet --all-targets -- --deny warnings
wait
[ ! -e "$work/failed" ]
