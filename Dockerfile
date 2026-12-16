FROM rust:1.95.0-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
RUN cargo build --locked --release -p carbon-relay

FROM debian:bookworm-slim
RUN useradd --system --uid 10001 --no-create-home relay \
 && install -d -o relay /var/spool/carbon-relay-ng
COPY --from=build /src/target/release/carbon-relay /usr/local/bin/carbon-relay
COPY LICENSE /usr/share/doc/carbon-relay-rs/LICENSE
USER relay
EXPOSE 2003/tcp 2003/udp 2013/tcp
ENTRYPOINT ["carbon-relay"]
CMD ["/etc/carbon-relay-ng.ini"]
