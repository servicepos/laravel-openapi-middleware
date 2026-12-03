<?php


namespace C1st\Middleware\OpenApiValidation\Helpers;

class Schema
{
    /**
     * Flattens allOf and turns nullable into a null type.
     */
    public static function openApiToJsonSchema(array $schema) : array
    {
        return \C1st\OpenApiValidation\openapi_to_json_schema($schema);
    }

    /**
     * @return array<int, array{type: string, format: string}> The formats a schema uses, except the native string formats
     */
    public static function getFormats(array $schema) : array
    {
        return \C1st\OpenApiValidation\schema_formats($schema);
    }
}
