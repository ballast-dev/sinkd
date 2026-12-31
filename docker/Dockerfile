ARG BASE=rust:1.100.1-slim-bookworm
FROM ${BASE}
ARG DISTRO=debian
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo
ENV PATH=/usr/local/cargo/bin:/usr/local/bin:/usr/bin

COPY --chmod=755 get_deps.sh get_tools.sh /usr/local/bin/
RUN bash /usr/local/bin/get_deps.sh ${DISTRO} && bash /usr/local/bin/get_tools.sh

WORKDIR /src


###########################################
## To keep host machine user permissions
## Do not remove
###########################################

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
