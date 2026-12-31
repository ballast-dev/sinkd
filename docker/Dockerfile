ARG BASE=rust:1.101-slim-bookworm
FROM ${BASE} AS build
ARG KIND=arch
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo
ENV PATH=/usr/local/cargo/bin:/usr/local/bin:/usr/bin

COPY --chmod=755 get_deps.sh /usr/local/bin/get_deps.sh
RUN bash /usr/local/bin/get_deps.sh ${KIND}
COPY --chmod=755 get_tools.sh /usr/local/bin/get_tools.sh
RUN bash /usr/local/bin/get_tools.sh

RUN --mount=type=bind,from=src,target=/src,rw <<BUILD_SINKD
TRIPLE=$(uname -m)-unknown-linux-musl
rustup target add $TRIPLE
cd /src
cargo build --workspace --release --locked --target $TRIPLE -p sinkd -p sinkd-srv
BUILD_SINKD

FROM alpine:3
RUN apk add --no-cache openssh tcpdump
COPY --from=build /src/target/*/release/sinkd /usr/local/bin/sinkd
COPY --from=build /src/target/*/release/sinkd-srv /usr/local/bin/sinkd-srv

WORKDIR /src



## To keep host machine user permissions
## DO NOT TOUCH

# Configure sudo to work without password for any user ID
# RUN echo 'ALL ALL=(ALL) NOPASSWD: ALL' >> /etc/sudoers

# COPY <<'EOF' /entrypoint.sh
# #!/bin/bash
# set -e

# # Create group first if it doesn't exist
# if ! getent group ${GID:-1000} >/dev/null 2>&1; then
#     groupadd -g ${GID:-1000} ${USERNAME:-hermes}
# fi

# # assume user mounts thier cwd from a home directory
# # so we create a user without home
# useradd --no-create-home \
#         --no-user-group \
#         -u ${UID:-1000} \
#         -g ${GID:-1000} \
#         -G sudo \
#         -s /usr/bin/bash \
#         ${USERNAME:-hermes}

# # If no arguments provided, default to bash
# if [ $# -eq 0 ]; then
#     exec su --pty -l ${USERNAME:-hermes} -c "cd ${WORKDIR:-/workspace} && exec /usr/bin/bash"
# else
#     exec su --pty -l ${USERNAME:-hermes} -c "cd ${WORKDIR:-/workspace} && $*"
# fi
# EOF

# RUN chmod +x /entrypoint.sh

# ENTRYPOINT ["/entrypoint.sh"]