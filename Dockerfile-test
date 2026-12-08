# syntax=docker/dockerfile:1
FROM rust:1.97-slim-bookworm AS build
WORKDIR /build
RUN apt-get update && apt-get install -y --no-install-recommends cmake make gcc g++ pkg-config && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock build.rs ./
COPY assets/browser.tar.gz ./assets/
COPY src ./src
COPY vendor ./vendor
COPY migrations ./migrations
RUN --mount=type=cache,id=sepbot-rust-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=sepbot-rust-release,target=/build/target,sharing=locked \
    cargo clean --release -p sep-bot && cargo build --locked --release -j 2 && cp target/release/sep-bot /usr/local/bin/sep-bot

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=build /usr/local/bin/sep-bot /usr/local/bin/sep-bot
COPY static ./static
COPY assets/docs.html assets/queues.html assets/openapi.json assets/openapi.yaml assets/swagger-ui-init.js ./assets/
ADD assets/browser.tar.gz ./assets/
ARG ENV_FILE=.production.env
RUN --mount=type=bind,source=env,target=/configuration \
    if [ -f "/configuration/${ENV_FILE}" ]; then mkdir -p env && cp "/configuration/${ENV_FILE}" env/.production.env && chown 65532:65532 env/.production.env && chmod 0400 env/.production.env; fi
ENV SEP_BOT_ENV=production RUN_DB_SETUP=false
USER 65532:65532
EXPOSE 3001
ENTRYPOINT ["sep-bot"]
CMD ["serve"]
