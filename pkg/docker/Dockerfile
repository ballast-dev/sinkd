# Alpine supplies nc for the TrueNAS healthcheck. The hub binary is static.
FROM alpine:3
ARG TARGETARCH
COPY sinkd-srv.${TARGETARCH} /usr/bin/sinkd-srv
EXPOSE 7447 7448 7449
ENTRYPOINT ["sinkd-srv"]
