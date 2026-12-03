<?php


namespace C1st\Middleware\OpenApiValidation;

use C1st\Middleware\OpenApiValidation\Exception\MissingFormatException;
use C1st\Middleware\OpenApiValidation\Formats\RespectValidator;
use C1st\OpenApiValidation\Spec;
use Throwable;

/**
 * The formats validated in PHP: custom formats added with OpenApiValidation::addFormat(), and
 * Respect\Validation rules for formats that are neither built in nor added.
 *
 * The extension calls resolve() and validate() while it validates.
 *
 * @internal
 */
final class FormatRegistry
{
    /** @var array<string, array<string, object|callable>> Validators by type and format */
    private array $formats = [];

    public function __construct(private Spec $spec, private bool $missingFormatException)
    {
    }

    /**
     * @param object|callable $format An object with a validate($data): bool method, or a callable taking the value
     */
    public function add(string $type, string $name, object|callable $format): void
    {
        $this->formats[$type][$name] = $format;
        $this->spec->registerFormat($type, $name);
    }

    /**
     * Called for a format the schema uses that has no validator yet: falls back to a Respect rule.
     *
     * @throws MissingFormatException When no Respect rule exists and missingFormatException is on
     */
    public function resolve(string $type, string $format): bool
    {
        if (isset($this->formats[$type][$format])) {
            return true;
        }
        try {
            $this->formats[$type][$format] = new RespectValidator($format);
            return true;
        } catch (Throwable $e) {
            if ($this->missingFormatException) {
                throw new MissingFormatException($type, $format, $e);
            }
            return false;
        }
    }

    public function validate(string $type, string $format, mixed $value): bool
    {
        $validator = $this->formats[$type][$format] ?? null;
        if (null === $validator) {
            return true;
        }
        if (is_object($validator) && method_exists($validator, 'validate')) {
            return (bool) $validator->validate($value);
        }
        return (bool) $validator($value);
    }
}
