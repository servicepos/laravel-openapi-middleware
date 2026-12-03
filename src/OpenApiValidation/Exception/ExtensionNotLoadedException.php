<?php


namespace C1st\Middleware\OpenApiValidation\Exception;

use RuntimeException;
use Throwable;

class ExtensionNotLoadedException extends RuntimeException
{
    public function __construct(?Throwable $previous = null)
    {
        parent::__construct(
            "The openapi_validation PHP extension is not loaded. Build it with `cargo build --release` in the package's ext/ directory and enable it with extension=/path/to/libopenapi_validation.so in php.ini.",
            0,
            $previous
        );
    }
}
