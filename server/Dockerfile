FROM lukemathwalker/cargo-chef:latest-rust-1 AS chef
WORKDIR /app

FROM chef AS planner
COPY server/Cargo.toml server/Cargo.lock ./
COPY server/src ./src
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
COPY --from=planner /app/recipe.json recipe.json
COPY server/Cargo.toml server/Cargo.lock ./
RUN cargo chef cook --release --locked --recipe-path recipe.json
COPY server/src ./src
RUN cargo build --release --locked --bin hulk-server

FROM debian:bookworm-slim AS runtime
WORKDIR /app
COPY --from=builder /app/target/release/hulk-server ./hulk-server
ENV PORT=8080
EXPOSE 8080
USER 10001:10001
CMD ["./hulk-server"]
