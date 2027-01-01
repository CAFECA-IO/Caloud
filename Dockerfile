FROM rust:1-bookworm AS build
# Info: (20270101 - Luphia) FR-ENV-06 Match Borg's pinned libmdbx. No runtime downloads.
ADD --checksum=sha256:1f7c4502adb435d9aee303b3675aafa3f2f70465fff32c64c37859ccf340fd48 https://static.crates.io/crates/mdbx-sys/mdbx-sys-14.4.0.crate /tmp/mdbx.crate
RUN tar -xzf /tmp/mdbx.crate -C /tmp --no-same-owner
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
COPY web/ web/
COPY scripts/runner-setup.sh scripts/runner-setup.sh
# Info: (20261219 - Luphia) 建置識別（ADR 0023）：docker build --build-arg CALOUD_COMMIT=$(git rev-parse --short HEAD) --build-arg CALOUD_BUILT_AT=$(date -u +%FT%TZ)
ARG CALOUD_COMMIT=dev
ARG CALOUD_BUILT_AT=dev
ENV CALOUD_COMMIT=$CALOUD_COMMIT CALOUD_BUILT_AT=$CALOUD_BUILT_AT
RUN gcc -std=gnu11 -pthread -shared -O2 -DNDEBUG=1 -fPIC -fstack-protector-strong -Wl,-z,relro,-z,now,-z,noexecstack -DMDBX_BUILD_FLAGS='"caloud-readonly"' -I/tmp/mdbx-sys-14.4.0/libmdbx /tmp/mdbx-sys-14.4.0/libmdbx/mdbx.c crates/caloud-runner/src/transfer/borg.c -o /tmp/reader.so && strip /tmp/reader.so
ENV CALOUD_MDBX_LIB=/tmp/reader.so
RUN cargo build --locked --release --bin caloud --bin caloud-agent

FROM docker:27-cli AS dockercli

FROM debian:bookworm-slim
ARG CALOUD_COMMIT=dev
LABEL org.opencontainers.image.revision=$CALOUD_COMMIT
# Info: (20261219 - Luphia) git：Git 來源 App（ADR 0009）
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates git && rm -rf /var/lib/apt/lists/*
COPY --from=dockercli /usr/local/bin/docker /usr/local/bin/docker
COPY --from=dockercli /usr/local/libexec/docker/cli-plugins/docker-compose /usr/local/libexec/docker/cli-plugins/docker-compose
COPY --from=build /src/target/release/caloud /usr/local/bin/caloud
# Info: (20261219 - Luphia) Runner agent：安裝到 Runner 主機時由映像取出（ADR 0018）
COPY --from=build /src/target/release/caloud-agent /usr/local/bin/caloud-agent
ENV CALOUD_DATA_DIR=/data
VOLUME /data
EXPOSE 80 443 8080
ENTRYPOINT ["caloud"]
