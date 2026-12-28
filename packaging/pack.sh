#!/bin/sh
# Packs the programs built for TARGET as one download of the release, in dist/:
#   sh packaging/pack.sh TARGET NAME      e.g. aarch64-unknown-linux-musl raspberrypi-aarch64
# Build them first: cargo build --release --locked --target TARGET
set -eu
cd "$(dirname "$0")/.."
target=$1
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
name=pi_opcua-v$version-$2
case $target in *windows*) exe=.exe ;; *) exe="" ;; esac
mkdir -p dist
rm -rf "dist/$name" "dist/$name.tar.gz" "dist/$name.zip"
mkdir "dist/$name"
cp "target/$target/release/pi_opcua_server$exe" "target/$target/release/pi_opcua_client$exe" \
    README.md LICENSE "dist/$name/"
cp src/default_server.toml "dist/$name/pi_opcua_server.toml"
cd dist
if [ -n "$exe" ]; then
    zip -q -r "$name.zip" "$name"
else
    tar czf "$name.tar.gz" --owner=0 --group=0 "$name"
fi
rm -r "$name"
ls -l "$name".*
