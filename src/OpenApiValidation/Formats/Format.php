<?php


namespace C1st\Middleware\OpenApiValidation\Formats;

/**
 * A custom format validator, for OpenApiValidation::addFormat().
 *
 * Any object with this validate() method works, such as an Opis\JsonSchema\Format.
 */
interface Format
{
    public function validate($data): bool;
}
