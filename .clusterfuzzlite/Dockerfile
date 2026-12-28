# ClusterFuzzLite's build image for the fuzz targets in fuzz/ (build.sh):
# OSS-Fuzz's Rust builder, with nightly Rust and cargo-fuzz. Pinned by
# digest; to move it, pull the new image and put its digest here.
FROM gcr.io/oss-fuzz-base/base-builder-rust@sha256:d00c92d66544aff1f020219c68ea9c5fabfd1dce786b4a7fefe1a3672d14ebff
COPY . $SRC/dbine
WORKDIR $SRC/dbine
COPY .clusterfuzzlite/build.sh $SRC/
# Only builds the fuzz targets in CI: no service here to check.
HEALTHCHECK NONE
