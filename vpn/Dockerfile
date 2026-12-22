# syntax=docker/dockerfile:1
# The VPN gateway SealSkin starts beside the sessions that chose a VPN: it holds the tunnel,
# forwards the sessions' traffic into it and nothing anywhere else, and answers their DNS.
# The same image, run as `sealskin-vpn route <address>`, is the one-shot helper that points a
# session's default route at the gateway from inside the session's network namespace; as `router`,
# the node's way from the sessions' networks to the server's, with sealskin-relay; as `resolver`,
# a session's names where its template names DNS servers of its own.
# The router's broadcast and multicast relay, static against musl.
FROM rust:1.100-alpine3.24 AS relay
WORKDIR /relay
COPY relay/ .
RUN cargo build --release --locked

FROM alpine:3.24
# The server pulls an image that does not name `router` here again: an earlier release's.
LABEL sealskin.modes="gateway route hostroute router resolver hub spoke peer peers addresses"
RUN apk add --no-cache wireguard-tools openvpn tailscale nftables dnsmasq iproute2 musl-utils curl
COPY --from=relay /relay/target/release/sealskin-relay /usr/local/bin/sealskin-relay
COPY entrypoint.sh /usr/local/bin/sealskin-vpn
RUN chmod 0755 /usr/local/bin/sealskin-vpn
HEALTHCHECK --interval=15s --timeout=5s --start-period=90s --start-interval=1s --retries=3 CMD ["/usr/local/bin/sealskin-vpn", "health"]
ENTRYPOINT ["/usr/local/bin/sealskin-vpn"]
CMD ["gateway"]
