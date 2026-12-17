# The OSS-Fuzz builder for the Rust server's fuzz workspace (crates/sealskin/fuzz): only what the
# workspace builds from, the crates and the two files the server's sources include from outside them.
FROM gcr.io/oss-fuzz-base/base-builder-rust
# libjpeg-turbo, which the JPEG target builds from its source with its SIMD code
RUN apt-get update && apt-get install -y --no-install-recommends cmake nasm
COPY Cargo.toml Cargo.lock VERSION $SRC/sealskin/
COPY crates $SRC/sealskin/crates
COPY server/app/Caddyfile.tpl $SRC/sealskin/server/app/
COPY .clusterfuzzlite/build.sh $SRC/
WORKDIR $SRC/sealskin
