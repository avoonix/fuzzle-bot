FROM rust:1.100.0-alpine as builder
WORKDIR /wd
RUN apk add --no-cache build-base && mkdir -p /rootfs && mkdir -m 1777 /rootfs/tmp
COPY Cargo.toml Cargo.lock ./
COPY .cargo .cargo
COPY --parents */Cargo.toml ./
RUN for d in */; do mkdir -p ${d}src && touch ${d}src/lib.rs; done \
 && echo 'fn main() {}' > fuzzle/src/main.rs \
 && cargo build --release
COPY . /wd
RUN touch */src/lib.rs fuzzle/src/main.rs && cargo build --release -vv

FROM scratch as runtime
COPY --from=builder /rootfs/ /
COPY --from=builder /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=builder /wd/target/release/fuzzle-bot /
USER 65534:65534
EXPOSE 3000
ENTRYPOINT ["/fuzzle-bot"]
CMD ["help"]
