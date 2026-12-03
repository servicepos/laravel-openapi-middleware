# Development image: PHP with headers (php-config), Rust toolchain and libclang for ext-php-rs.
#   docker build -t openapi-validation-dev .
#   docker run --rm -v "$PWD":/app openapi-validation-dev sh -c 'composer build-ext && composer test'
ARG PHP_VERSION=8.4
FROM php:${PHP_VERSION}-cli

RUN apt-get update \
    && apt-get install -y --no-install-recommends clang libclang-dev git unzip curl ca-certificates python3 \
    && rm -rf /var/lib/apt/lists/*

ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:$PATH
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable

COPY --from=composer:2 /usr/bin/composer /usr/bin/composer

# `composer build-ext` builds the extension into the mounted checkout
RUN echo "extension=/app/ext/target/release/libopenapi_validation.so" > /usr/local/etc/php/conf.d/openapi_validation.ini

WORKDIR /app
