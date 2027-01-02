FROM alpine:3
RUN apk add --no-cache tcpdump \
    && adduser -D tony
COPY bin/sinkd bin/sinkd-srv /usr/local/bin/
RUN chmod +x /usr/local/bin/sinkd /usr/local/bin/sinkd-srv
COPY entrypoint.sh /usr/local/bin/sinkd-client-entry
RUN chmod +x /usr/local/bin/sinkd-client-entry
ENTRYPOINT ["sinkd-client-entry"]