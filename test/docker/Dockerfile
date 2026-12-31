FROM rust:1.101-bookworm AS build
ARG REFLECT_VERSION=0.4.0
RUN apt-get update -qq \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        musl-tools clang libclang-dev pkg-config \
    && rm -rf /var/lib/apt/lists/*
RUN curl -fsSL https://reflect.ballast.dev/install.sh | sh
RUN --mount=type=bind,source=.,target=/src \
    triple="$(uname -m)-unknown-linux-musl" \
    && cargo build -p sinkd -p sinkd-srv --release --locked --target "$triple"

FROM alpine:3
RUN apk add --no-cache openssh tcpdump
COPY --from=build /src/target/$(uname -m)-unknown-linux-musl/release/sinkd /usr/local/bin/sinkd
COPY --from=build /src/target/$(uname -m)-unknown-linux-musl/release/sinkd-srv /usr/local/bin/sinkd-srv
COPY --from=build /usr/local/bin/reflect /usr/local/bin/reflect
COPY entrypoint.sh /usr/local/bin/sinkd-client-entry
RUN chmod +x /usr/local/bin/* \
    && ssh-keygen -A \
    && adduser -D someone \
    && sed -i 's/^someone:!/someone:*/' /etc/shadow \
    && mkdir -p /Users \
    && adduser -D -h /Users/someone someone-laptop \
ENTRYPOINT ["sinkd-client-entry"]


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