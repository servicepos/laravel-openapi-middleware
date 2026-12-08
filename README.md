> [!IMPORTANT]
> This is a heavily modified fork of [hkarlstrom/openapi-validation-middleware](https://github.com/hkarlstrom/openapi-validation-middleware). It has been rewritten to be a laravel only middleware, such that it can be used in laravel projects without the need for any psr-15 bridge libraries. The tests have been rewritten with Pest for better readablity.

# OpenAPI Validation Middleware for Laravel

Laravel [OpenAPI](https://www.openapis.org/) Validation Middleware

The middleware parses an OpenAPI definition document (openapi.json or openapi.yaml) and validates:
* Request parameters (path, query)
* Request body
* Response body

This middleware is specifically designed for [Laravel](https://laravel.com/) applications and integrates seamlessly with Laravel's request/response system.

All testing has been done using Laravel Framework. The tests are done with a openapi.json file that is valid according to [Swagger/OpenAPI CLI](https://www.npmjs.com/package/swagger-cli)

Loading the document, matching paths and validating data happen in a PHP extension written in Rust with [ext-php-rs](https://github.com/extphprs/ext-php-rs) (in [`ext/`](ext)). The middleware class connects it to Laravel's requests and responses.

A spec file is compiled once: `$ref`s resolved, schemas converted to JSON Schema and paths indexed. The result is written to a cache file and memory-mapped read-only, so every PHP process on the server (each PHP-FPM worker, or an Octane server) reads the same copy from the OS page cache instead of holding its own. The first process to load a changed spec (by modification time and size) compiles it again: about 30 ms for a 1.2 MB spec. Every other load maps the file, in about 2 ms, once per process.

The cache file is kept in `openapi-validation-{user id}` in the temp directory (`TMPDIR`, else `/tmp`), created readable only by that user. A directory that is not that user's, that others can write to, or that is a symlink is not used: the spec is then compiled in memory in each process. Set the environment variable `OPENAPI_VALIDATION_CACHE_DIR` to another directory, or to `off` to compile in memory in each process instead. PHP-FPM clears the environment of its workers by default: pass it with `env[OPENAPI_VALIDATION_CACHE_DIR] = ...` in the pool configuration. A spec passed as an array is never cached to a file.


## Installation

The middleware needs the `openapi_validation` extension. Without it, it throws an `ExtensionNotLoadedException`.

Install the package with [Composer](https://getcomposer.org/download):
```shell
composer require c1st/laravel-openapi-middleware
```

### Prebuilt extension (Elastic Beanstalk, Amazon Linux 2023, macOS)

Release tags carry the extension prebuilt for PHP 8.5 and 8.6 (NTS) on Amazon Linux 2023 (x86_64 and aarch64) and on macOS with Apple silicon (arm64), in the package's `extension/` folder, so nothing compiles it. Until Amazon Linux 2023 packages PHP 8.6, its build compiles the latest PHP 8.6 release from source to build against, with the same extension ABI as Amazon Linux's own.

For local development with [Laravel Herd](https://herd.laravel.com) (PHP 8.5 or 8.6), install it once (it serves every site on that PHP version) and again after each update of the package, then restart Herd:
```shell
php vendor/bin/openapi-validation-extension --install
herd restart
```
Herd's PHP has no extension directory, so the installer puts the file in Herd's PHP config folder (`~/Library/Application Support/Herd/config/php/85`) and enables it there by its full path. Homebrew's PHP works the same way, with its own extension directory.

To install it whenever Composer installs or updates packages, add it to the app's `composer.json` scripts. `--optional` turns a failure (no build for this PHP, or no write access) into a warning, so `composer install` still succeeds in CI or as a normal user, and an install that is already up to date does nothing:
```json
"scripts": {
    "post-install-cmd": ["@php vendor/bin/openapi-validation-extension --install --optional"],
    "post-update-cmd": ["@php vendor/bin/openapi-validation-extension --install --optional"]
}
```
PHP still has to be restarted to load a new build.

On a server, as root, this copies the one that matches the running PHP into its `extension_dir` and enables it:
```shell
php vendor/bin/openapi-validation-extension --install
```
Without `--install` it prints the path of the matching file. On Elastic Beanstalk, run it from a predeploy hook, which runs as root after `composer install`, before PHP-FPM is started with the new version. Commit the hook as executable (`chmod +x`), as `.platform/hooks/predeploy/10-openapi-validation.sh` and, for configuration deployments, `.platform/confighooks/predeploy/10-openapi-validation.sh`:
```shell
#!/bin/sh
set -e
php vendor/bin/openapi-validation-extension --install
```

### Building the extension

Elsewhere, build it with a [Rust toolchain](https://rustup.rs), the PHP development files (`php-config`, e.g. the `php-dev` package) and libclang:
```shell
cargo build --release --manifest-path ext/Cargo.toml
```
Then load `ext/target/release/libopenapi_validation.so` (`.dylib` on macOS) in php.ini:
```ini
extension=/path/to/libopenapi_validation.so
```
Laravel Herd's PHP loads it from its full path (`extension="/path/to/…"` in Herd's php.ini).

### Releasing

The [Release workflow](.github/workflows/release.yml) builds and tests the extension in Amazon Linux 2023 and on macOS, and tags a commit that carries the binaries. Start it with a build tag on the commit to release; the release tag drops the `build/` prefix, and a version with a hyphen becomes a pre-release (a Composer beta):
```shell
git tag build/v3.0.0-beta.1 && git push origin build/v3.0.0-beta.1
```
Pull requests that change the extension or the build run the same builds and tests without releasing.

### Development

To work on the package without a local PHP toolchain, use the Docker image in the repository:
```shell
docker build -t openapi-validation-dev .
docker run --rm -v "$PWD":/app -w /app openapi-validation-dev sh -c 'composer build-ext && composer install && composer test'
```

Use [Swagger/OpenAPI CLI](https://www.npmjs.com/package/swagger-cli) to validate openapi.json/openapi.yaml file, as the middleware assumes it to be valid.


## Usage

### Global Middleware Registration

Register the middleware globally in `app/Http/Kernel.php`:

```php
protected $middleware = [
    // ... other middleware
    \C1st\Middleware\OpenApiValidation::class,
];
```

### Route-Specific Middleware

Register as a route middleware in `app/Http/Kernel.php`:

```php
protected $middlewareAliases = [
    // ... other middleware
    'openapi' => \C1st\Middleware\OpenApiValidation::class,
];
```

Then use it on specific routes:

```php
Route::middleware('openapi')->group(function () {
    Route::get('/api/users', [UserController::class, 'index']);
    Route::post('/api/users', [UserController::class, 'store']);
});
```

### Basic Usage with Configuration

```php
// In a service provider or controller
$middleware = new \C1st\Middleware\OpenApiValidation('/path/to/openapi.json', [
    'validateRequest' => true,
    'validateResponse' => true,
]);
```


| type                       | format    | default | description |
| -------------------------- | --------- | ------- | --- |
| additionalParameters       | bool      | false   | Allow additional parameters in query |
| beforeHandler              | callable  | null    | Instructions [below](README.md#beforehandler) |
| errorHandler               | callable  | null    | Instructions [below](README.md#errorhandler) |
| exampleResponse            | bool      | false   | Return example response from openapi.json/openapi.yaml if route implementation is empty |
| missingFormatException     | bool      | true    | Throw an exception if a format validator is missing |
| pathNotFoundException      | bool      | true    | Throw an exception if the path is not found in openapi.json/openapi.yaml |
| routePrefix                | string    | null    | Resolve the path from the matched Laravel route instead of matching the request URI against every path in the spec. Set it to the route prefix that the spec's server URL maps to, e.g. `api`. A route that isn't in the spec counts as path not found; requests without a matched route, or outside the prefix, still use URI matching |
| setDefaultParameters       | bool      | false   | Set the default parameter values for missing parameters and alter the request object |
| strictEmptyArrayValidation | bool      | false   | Consider empty array when object is expected as validation error |
| stripResponse              | bool      | false   | Strip additional attributes from response to prevent response validation error |
| stripResponseHeaders       | bool      | false   | Strip additional headers from response to prevent response validation error |
| validateError              | bool      | false   | Should the error response be validated |
| validateRequest            | bool      | true    | Should the request be validated |
| validateResponse           | bool      | true    | Should the response's body be validated |
| validateResponseHeaders    | bool      | false   | Should the response's headers be validated |
| validateSecurity           | callable  | null    | Instructions [below](README.md#validateSecurity) |


#### beforeHandler
If defined, the function is called when the request validation fails before the next incoming middleware is called. You can use this to alter the request before passing it to the next incoming middleware in the stack. If it returns anything else than \Illuminate\Http\Request an exception will be thrown. The `array $errors` is an array containing all the validation errors.
```php
$options = [
    'beforeHandler' => function (\Illuminate\Http\Request $request, array $errors) : \Illuminate\Http\Request {
        // Alter request
        return $request;
    }
];
```

#### errorHandler
If defined, the function is called instead of the default error handler. If it returns anything else than \Illuminate\Http\Response or \Illuminate\Http\JsonResponse it will fallback to the default error handler.
```php
$options = [
    'errorHandler' => function (int $code, string $message, array $errors) : \Illuminate\Http\JsonResponse {
        // Create custom error response
        return response()->json([
            'error' => $message,
            'details' => $errors
        ], $code);
    }
];
```


## Formats

There are two ways to validate formats not defined in the [OAS](https://swagger.io/specification/#dataTypes) specification. You can implement a custom format validator and add it to the middleware, or use the build in support for the [Respect Validation](http://respect.github.io/Validation/) libray.

#### Custom validator

A format validator is an object with a `validate($data): bool` method, such as a `C1st\Middleware\OpenApiValidation\Formats\Format` (validators written for the 2.x versions against `Opis\JsonSchema\Format` should implement it instead, as the package no longer requires opis/json-schema), or a callable:

```php
class MyOwnFormat implements C1st\Middleware\OpenApiValidation\Formats\Format {
    public function validate($data) : bool
    {
        // Validate data
        // $isValid = ...
        return $isValid;
    }
}

$mw = new C1st\Middleware\OpenApiValidation('/path/to/openapi.json');
$mw->addFormat('string', 'my-own-format', new MyOwnFormat());
$mw->addFormat('string', 'even-length', fn ($data) => strlen($data) % 2 === 0);
```

The extension validates the formats of the OAS and JSON Schema specifications natively (`date`, `date-time`, `email`, `uuid`, `ipv4`, `uri`, ...). `email`, `hostname` and the URI formats follow their RFCs closely, but are not PHP's `filter_var()` rules that opis/json-schema used, so rare edge cases can be judged differently.

#### Respect Validation

You can use [all the validators](http://respect.github.io/Validation/docs/validators.html) just by setting the `format` property in your openapi.json/openapi.yaml file.
```json
"schema":{
    "type" : "string",
    "format": "country-code"
}
```
The `country-code` value will resolve to the `v::countryCode()` validator.

You can also pass arguments to the validator defined in the format attribute:

```json
"schema": {
    "type": "string",
    "format":"ends-with('@gmail.com')"
}
```
or
```json
"schema": {
    "type": "integer",
    "format":"between(10, 20)"
}
```

## Benchmark

`bench/` times the middleware on every operation of the [Customers 1st API spec](https://api-docs.c1st.com/spec.json), with requests and responses generated from its schemas, against the last pure-PHP version (`bc028db`, on opis/json-schema). Each request is validated in full, response included. "FPM" builds the middleware for each request, as PHP-FPM does; "Octane" reuses one instance.

![Benchmark results](bench/results/results.svg)

The numbers are in [bench/results/results.md](bench/results/results.md). To run it again:
```shell
docker build -t openapi-validation-dev .
docker run --rm -v "$PWD":/app openapi-validation-dev composer bench
```
`SPEC` (a URL or a path) and `BASELINE` (a git revision) change what it runs against. `BENCH_OPTIONS` (JSON) sets middleware options, such as `{"validateResponse":false}` to time request validation alone, and `BENCH_SPEC=array` passes the spec as an OPcached PHP array instead of a path.

`bench/api.py` times live requests instead: the same GET endpoints on a deployment with the pure-PHP middleware (production) and one with the extension (staging), interleaved and paced under the API's rate limit, and charts them in `bench/results/api.svg`. These are whole requests, servers and database included, so its "No route" case, Laravel without the middleware, shows how far the two servers differ by themselves:
```shell
API_TOKEN=... python3 bench/api.py
```

`bench/ab.py` compares the two versions on one server instead. The Customers 1st app reports, outside production and on staging, the middleware's own time (validation without the controller) and its PHP-FPM worker's memory in a `Server-Timing` header. Run it once with each version deployed to the same server; after the second run it writes `bench/results/ab.svg` and `ab.md`, with private and shared memory per worker:
```shell
API_TOKEN=... AB_API=https://staging-api.c1st.com/api python3 bench/ab.py
```

## License

The OpenAPI Validation Middleware is licensed under the MIT license. See [License File](LICENSE) for more information.
