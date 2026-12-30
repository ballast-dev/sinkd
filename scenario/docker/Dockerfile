FROM alpine:3
# openssh, tcpdump, and reflect (when bin/ has it) back the suite checks.
RUN apk add --no-cache openssh tcpdump
COPY bin/ /usr/local/bin/
COPY entrypoint.sh /usr/local/bin/sinkd-client-entry
RUN chmod +x /usr/local/bin/* \
    && ssh-keygen -A \
    && adduser -D tony \
    && sed -i 's/^tony:!/tony:*/' /etc/shadow \
    && mkdir -p /Users \
    && adduser -D -h /Users/tony tony-laptop \
    && adduser -D sam \
    && sed -i 's/^sam:!/sam:*/' /etc/shadow
ENTRYPOINT ["sinkd-client-entry"]
