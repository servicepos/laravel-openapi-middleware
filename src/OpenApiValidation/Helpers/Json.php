<?php


namespace C1st\Middleware\OpenApiValidation\Helpers;

class Json
{
    /**
     * Removes a path from an array. The first segment of the path matches every key.
     */
    public static function remove(array $json, array $path) : array
    {
        return \C1st\OpenApiValidation\json_remove($json, $path);
    }

    /**
     * Sets additionalProperties on every node that has properties.
     */
    public static function additionalProperties(array $json, bool $allowAdditionalProperties) : array
    {
        return \C1st\OpenApiValidation\json_additional_properties($json, $allowAdditionalProperties);
    }
}
