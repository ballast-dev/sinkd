FROM alpine:3
RUN apk add --no-cache openssh tcpdump \
    && ssh-keygen -A \
    && adduser -D tony \
    && adduser -D sam \
    && mkdir -p /Users/tony
COPY bin/sinkd bin/sinkd-srv bin/reflect /usr/local/bin/
RUN chmod +x /usr/local/bin/sinkd /usr/local/bin/sinkd-srv /usr/local/bin/reflect
COPY entrypoint.sh /usr/local/bin/sinkd-client-entry
RUN chmod +x /usr/local/bin/sinkd-client-entry
ENTRYPOINT ["sinkd-client-entry"]