FROM rust:1.88-alpine3.22 AS build
LABEL maintainer="Mikael Dúi Bolinder <asknavidrome@bolinder.uk>"
LABEL org.opencontainers.image.source=https://github.com/mikaeldui/asknavidrome

RUN apk add --no-cache build-base musl-dev

WORKDIR /app
COPY Cargo.toml ./
COPY Cargo.lock ./
COPY src ./src
RUN cargo build --locked --release

FROM alpine:3.22.1
LABEL maintainer="Mikael Dúi Bolinder <asknavidrome@bolinder.uk>"
LABEL org.opencontainers.image.source=https://github.com/mikaeldui/asknavidrome

RUN apk add --no-cache ca-certificates

COPY --from=build /app/target/release/asknavidrome /usr/local/bin/asknavidrome

EXPOSE 5000

ENTRYPOINT ["/usr/local/bin/asknavidrome"]
