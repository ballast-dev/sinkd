# The hub binary is static. wget is for the health check.
FROM alpine:3
ARG TARGETARCH
COPY sinkd-srv.${TARGETARCH} /usr/bin/sinkd-srv
EXPOSE 7447 7448 7449 7450
VOLUME ["/config", "/data"]
ENV SINKD_ADMIN_PASSWORD=""
HEALTHCHECK --interval=30s --timeout=3s --start-period=10s \
  CMD wget -q -O /dev/null http://127.0.0.1:7450/healthz || exit 1
ENTRYPOINT ["sinkd-srv"]
CMD ["--web-tls=off", "--state-dir", "/config", "--sync-root", "/data", "--runtime-dir", "/tmp"]
