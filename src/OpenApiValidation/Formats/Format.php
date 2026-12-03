<?php


namespace C1st\Middleware\OpenApiValidation\Formats;

/**
 * A custom format validator, for OpenApiValidation::addFormat().
 *
 * Any object with this validate() method works. The package no longer requires opis/json-schema:
 * validators that implemented Opis\JsonSchema\Format should implement this interface instead.
 */
interface Format
{
    public function validate($data): bool;
}
