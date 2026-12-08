<?php

// Stubs for the openapi_validation extension (ext/), for static analysis and IDEs.

namespace C1st\OpenApiValidation {

    /**
     * A loaded OpenAPI document and the validation of requests and responses against it.
     *
     * The validate methods call $formats->resolve(string $type, string $format): bool for formats
     * that are neither built in nor registered, and $formats->validate(string $type, string $format, mixed $value): bool
     * for registered ones.
     */
    final class Spec
    {
        private function __construct() {}

        /** Loads a .json, .yaml or .yml file. @throws \Exception */
        public static function fromFile(string $path): Spec {}

        public static function fromArray(array $spec): Spec {}

        /** A spec sharing this one's document and caches, without registered formats. */
        public function fork(): Spec {}

        public function registerFormat(string $type, string $format): void {}

        /** @return array{path: string, parameters: array<string, mixed>}|null */
        public function findPath(string $uri, string $method): ?array {}

        /** @return array{path: string, names: list<string>}|null */
        public function findRoutePath(string $route_uri, string $method): ?array {}

        public function security(string $path, string $method): array {}

        public function securityScheme(string $name): ?array {}

        /** @return array{errors: list<array<string, mixed>>, query: array|null} */
        public function validateParameters(string $path, string $method, array $path_values, array $query, array $headers, array $options, object $formats): array {}

        /** @return list<array<string, mixed>> */
        public function validateRequestBody(string $path, string $method, ?string $media_type, bool $present, ?string $json, array $form, array $files, array $options, object $formats): array {}

        /** @return array{errors: list<array<string, mixed>>, body: string|null} */
        public function validateResponseBody(string $path, string $method, int $status, ?string $media_type, string $content, array $options, object $formats): array {}

        /** @return array{errors: list<array<string, mixed>>, remove: list<string>} */
        public function validateResponseHeaders(string $path, string $method, int $status, array $headers, array $options, object $formats): array {}

        /** @return array{status: int, mediaType: string, example: mixed}|null */
        public function exampleResponse(string $path, string $method, ?string $media_type): ?array {}
    }

    function openapi_to_json_schema(array $schema): array {}

    /** @return list<array{type: string, format: string}> */
    function schema_formats(array $schema): array {}

    function json_additional_properties(array $json, bool $allow): array {}

    function json_remove(array $json, array $path): array {}
}
