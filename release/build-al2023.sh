#!/bin/sh
# Builds the extension for the PHP of Amazon Linux 2023 (the Elastic Beanstalk PHP platform), runs
# the test suite against the build, and copies it to extension/ under the name the installer
# looks for: openapi_validation-php<version>-nts-<arch>-linux-gnu.so.
#
# Runs inside an amazonlinux:2023 container of the target CPU, from the repository root:
#   docker run --rm -v "$PWD":/src -w /src -e PHP_VERSION=8.5 amazonlinux:2023 release/build-al2023.sh
set -eu
PHP_VERSION=${PHP_VERSION:-8.5}

echo "Installing PHP $PHP_VERSION and the build tools"
dnf install -y -q "php$PHP_VERSION-cli" "php$PHP_VERSION-devel" "php$PHP_VERSION-mbstring" "php$PHP_VERSION-xml" \
    clang clang-devel gcc git unzip findutils which >/dev/null
export PHP=/usr/bin/php PHP_CONFIG=/usr/bin/php-config
if ! command -v cargo >/dev/null; then
    curl -sSf https://sh.rustup.rs | sh -s -- -y -q --profile minimal --default-toolchain stable
fi
export PATH="$HOME/.cargo/bin:$PATH"

echo "Building against $(php -r 'echo PHP_VERSION;') ($(uname -m), glibc $(ldd --version | head -1 | awk '{print $NF}'))"
# A separate target dir keeps this build apart from one made on the host
CARGO_TARGET_DIR=ext/target/al2023 cargo build --quiet --release --manifest-path ext/Cargo.toml
built=ext/target/al2023/release/libopenapi_validation.so

name="openapi_validation-php$PHP_VERSION-nts-$(uname -m)-linux-gnu.so"
mkdir -p extension
cp "$built" "extension/$name"

echo "Testing extension/$name"
if ! command -v composer >/dev/null; then
    curl -sSf https://getcomposer.org/installer | php -- --quiet --install-dir=/usr/local/bin --filename=composer
fi
# The dev dependencies (Pest 2) predate PHP 8.5 in their constraints, but run on it
composer install --quiet --no-progress --no-interaction --ignore-platform-req=php
php -d "extension=$(pwd)/extension/$name" vendor/bin/pest
echo "Built extension/$name"
