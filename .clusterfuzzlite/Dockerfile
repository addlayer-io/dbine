# ClusterFuzzLite's build image for the fuzz targets in fuzz/ (build.sh):
# OSS-Fuzz's Rust builder, with nightly Rust and cargo-fuzz. Pinned by
# digest; to move it, pull the new image and put its digest here.
FROM gcr.io/oss-fuzz-base/base-builder-rust@sha256:99ce521d18330119973205ac941a46f3aa5a1b13eb41d193127d1a1321e95c84
COPY . $SRC/dbine
WORKDIR $SRC/dbine
COPY .clusterfuzzlite/build.sh $SRC/
# Only builds the fuzz targets in CI: no service here to check.
HEALTHCHECK NONE
