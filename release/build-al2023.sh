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
dnf install -y -q clang clang-devel gcc git unzip findutils which >/dev/null
if dnf install -y -q "php$PHP_VERSION-cli" "php$PHP_VERSION-devel" "php$PHP_VERSION-mbstring" "php$PHP_VERSION-xml" >/dev/null 2>&1; then
    export PHP=/usr/bin/php PHP_CONFIG=/usr/bin/php-config
else
    # Amazon Linux adds a PHP version some time after its release: until then, build the latest
    # release of it from source, NTS as Amazon Linux's own, which has the same extension ABI
    echo "Amazon Linux 2023 has no PHP $PHP_VERSION package: building it from source"
    dnf install -y -q make xz tar libxml2-devel sqlite-devel openssl-devel zlib-devel >/dev/null
    # The latest release and its checksum, from php.net
    set -- $(curl -sSf "https://www.php.net/releases/index.php?json&version=$PHP_VERSION" | python3 -c '
import json, sys
release = json.load(sys.stdin)
print(release["version"], next(s["sha256"] for s in release["source"] if s["filename"].endswith(".tar.xz")))')
    release=$1
    curl -sSfL "https://www.php.net/distributions/php-$release.tar.xz" -o /tmp/php.tar.xz
    echo "$2  /tmp/php.tar.xz" | sha256sum -c --quiet
    tar -xJf /tmp/php.tar.xz -C /tmp
    (cd "/tmp/php-$release" \
        && ./configure --quiet --prefix=/opt/php --disable-cgi --disable-phpdbg --enable-mbstring --disable-mbregex \
            --with-openssl --with-zlib >/dev/null \
        && make --quiet -j"$(nproc)" >/dev/null \
        && make --quiet install >/dev/null)
    export PHP=/opt/php/bin/php PHP_CONFIG=/opt/php/bin/php-config PATH="/opt/php/bin:$PATH"
fi
if ! command -v cargo >/dev/null; then
    curl -sSf https://sh.rustup.rs | sh -s -- -y -q --profile minimal --default-toolchain stable
fi
export PATH="$HOME/.cargo/bin:$PATH"

echo "Building against $("$PHP" -r 'echo PHP_VERSION;') ($(uname -m), glibc $(ldd --version | head -1 | awk '{print $NF}'))"
# A separate target dir keeps this build apart from one made on the host
CARGO_TARGET_DIR=ext/target/al2023 cargo build --quiet --release --manifest-path ext/Cargo.toml
built=ext/target/al2023/release/libopenapi_validation.so

name="openapi_validation-php$PHP_VERSION-nts-$(uname -m)-linux-gnu.so"
mkdir -p extension
cp "$built" "extension/$name"

echo "Testing extension/$name"
if ! command -v composer >/dev/null; then
    curl -sSf https://getcomposer.org/installer | "$PHP" -- --quiet --install-dir=/usr/local/bin --filename=composer
fi
# The dev dependencies may not list the newest PHP in their constraints yet, but run on it
"$PHP" "$(command -v composer)" install --quiet --no-progress --no-interaction --ignore-platform-req=php
"$PHP" -d "extension=$(pwd)/extension/$name" vendor/bin/pest
echo "Built extension/$name"
