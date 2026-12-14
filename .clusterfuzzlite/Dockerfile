# ClusterFuzzLite's build image for the fuzz targets in fuzz/ (build.sh):
# OSS-Fuzz's Rust builder, with nightly Rust and cargo-fuzz. Pinned by
# digest; to move it, pull the new image and put its digest here.
FROM gcr.io/oss-fuzz-base/base-builder-rust@sha256:728df31ce4865904cf5a222e2744af838873cf4bb5f30d6931a5614788d25261
COPY . $SRC/dbine
WORKDIR $SRC/dbine
COPY .clusterfuzzlite/build.sh $SRC/
# Only builds the fuzz targets in CI: no service here to check.
HEALTHCHECK NONE
