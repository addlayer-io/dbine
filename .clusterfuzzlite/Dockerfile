# ClusterFuzzLite's build image for the fuzz targets in fuzz/ (build.sh):
# OSS-Fuzz's Rust builder, with nightly Rust and cargo-fuzz. Pinned by
# digest; to move it, pull the new image and put its digest here.
FROM gcr.io/oss-fuzz-base/base-builder-rust@sha256:6f8e76ed447d22b110c981db608e20d9cd4d3a805d4276f356d28f8462314164
COPY . $SRC/dbine
WORKDIR $SRC/dbine
COPY .clusterfuzzlite/build.sh $SRC/
# Only builds the fuzz targets in CI: no service here to check.
HEALTHCHECK NONE
