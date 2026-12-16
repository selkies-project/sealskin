# The OSS-Fuzz builder for the Rust server's fuzz workspace (crates/sealskin/fuzz).
FROM gcr.io/oss-fuzz-base/base-builder-rust
COPY . $SRC/sealskin
COPY .clusterfuzzlite/build.sh $SRC/
WORKDIR $SRC/sealskin
