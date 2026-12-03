<?php

namespace C1st\Middleware;

use Closure;
use C1st\Middleware\OpenApiValidation\Exception\BeforeHandlerException;
use C1st\Middleware\OpenApiValidation\Exception\ExtensionNotLoadedException;
use C1st\Middleware\OpenApiValidation\Exception\FileNotFoundException;
use C1st\Middleware\OpenApiValidation\Exception\InvalidOptionException;
use C1st\Middleware\OpenApiValidation\Exception\PathNotFoundException;
use C1st\Middleware\OpenApiValidation\FormatRegistry;
use C1st\OpenApiValidation\Spec;
use Illuminate\Http\JsonResponse;
use Illuminate\Http\Request;
use Illuminate\Http\Response;
use Illuminate\Routing\Route;
use Symfony\Component\HttpFoundation\File\UploadedFile;

/**
 * Laravel middleware that validates requests and responses against an OpenAPI document.
 *
 * Loading the document, matching paths and validating data happen in the openapi_validation
 * extension (written in Rust, see ext/). This class connects it to Laravel's requests and responses.
 */
class OpenApiValidation
{
    private Spec $spec;
    private FormatRegistry $formats;

    private $options = [
        'additionalParameters'       => false,
        'beforeHandler'              => null,
        'errorHandler'               => null,
        'exampleResponse'            => false,
        'missingFormatException'     => true,
        'pathNotFoundException'      => true,
        'setDefaultParameters'       => false,
        'stripResponse'              => false,
        'stripResponseHeaders'       => false,
        'validateError'              => false,
        'validateRequest'            => true,
        'validateResponse'           => true,
        'validateResponseHeaders'    => false,
        'strictEmptyArrayValidation' => false,
        'validateSecurity'           => null,
        'routePrefix'                => null,
    ];

    /** @var array<string, Spec> Loaded documents keyed by file path and modification time */
    private static array $specs = [];

    /**
     * @param string|array $schema
     * @param array        $options
     */
    public function __construct($schema, array $options = [])
    {
        if (! extension_loaded('openapi_validation')) {
            throw new ExtensionNotLoadedException();
        }
        if (is_string($schema) && ! file_exists($schema)) {
            throw new FileNotFoundException($schema);
        }
        $this->spec = is_array($schema) ? Spec::fromArray($schema) : self::loadFile($schema);
        $allOptions = array_keys($this->options);

        foreach ($options as $option => $value) {
            if (in_array($option, $allOptions)) {
                $this->options[$option] = $value;
            } else {
                throw new InvalidOptionException($option);
            }
        }

        $this->formats = new FormatRegistry($this->spec, (bool) $this->options['missingFormatException']);
    }

    /**
     * A document is parsed once per file and process; each middleware gets its own formats.
     */
    private static function loadFile(string $file): Spec
    {
        $key = $file . '|' . filemtime($file);
        self::$specs[$key] ??= Spec::fromFile($file);

        return self::$specs[$key]->fork();
    }

    /**
     * Adds a validator for a format.
     *
     * @param object|callable $format An object with a validate($data): bool method (such as a
     *                                Formats\Format or an Opis\JsonSchema\Format), or a callable taking the value
     */
    public function addFormat(string $type, string $name, object|callable $format)
    {
        $this->formats->add($type, $name, $format);
    }

    /**
     * Handle an incoming request.
     *
     * @param  \Illuminate\Http\Request  $request
     * @param  \Closure  $next
     * @return mixed
     */
    public function handle(Request $request, Closure $next)
    {
        $method         = mb_strtolower($request->getMethod());
        $pathParameters = [];
        $routeUri       = $this->getRouteUriWithoutPrefix($request);
        $path           = null !== $routeUri
            ? $this->getPathFromRoute($request->route(), $routeUri, $method, $pathParameters)
            : $this->getPathFromUri($request->getRequestUri(), $method, $pathParameters);

        // If cors preflight request, dont do anything
        if ('options' == $method && $request->hasHeader('Access-Control-Request-Method')) {
            return $next($request);
        }

        if (null === $path && $this->options['pathNotFoundException']) {
            throw new PathNotFoundException($method, $request->getRequestUri());
        }
        if (null === $path) {
            return $next($request);
        }

        if (null !== $this->options['validateSecurity'] && $response = $this->validateSecurity($path, $method, $request)) {
            return $response;
        }
        if ($this->options['validateRequest']
            && $errors = $this->validateRequest($request, $path, $method, $pathParameters)) {
            if (is_callable($this->options['beforeHandler'])) {
                $beforeRequest = $this->options['beforeHandler']($request, $errors);
                if ($beforeRequest instanceof Request) {
                    $response = $next($beforeRequest);
                } else {
                    throw new BeforeHandlerException(gettype($beforeRequest));
                }
            } else {
                $response = $this->error(400, 'Request validation failed', $errors);
                if (! $this->options['validateError']) {
                    return $response;
                }
            }
        } else {
            $response = $next($request);
        }

        if (204 == $response->getStatusCode()) {
            return $response;
        }

        if ($this->options['exampleResponse']
            && '' === $response->getContent()) {
            $response = $this->setExampleResponse($request, $response, $path, $method);
        }

        if ($this->options['validateResponse']
            && $errors = $this->validateResponseBody($response, $path, $method)) {
            return $this->error(400, 'Response validation failed', $errors);
        }

        if ($this->options['validateResponseHeaders']
            && $errors = $this->validateResponseHeaders($response, $path, $method)) {
            return $this->error(400, 'Response validation failed', $errors);
        }

        return $response;
    }

    /**
     * Match the request URI against every path in the spec, retrying without leading segments to skip a base path.
     *
     * @param array<string, mixed> $pathParameters Filled with the path parameter values, keyed by their name in the spec
     */
    private function getPathFromUri(string $uri, string $method, array &$pathParameters): ?string
    {
        $found = $this->spec->findPath($uri, $method);
        if (null === $found) {
            return null;
        }
        $pathParameters = $found['parameters'];

        return $found['path'];
    }

    /**
     * The matched route's URI relative to the `routePrefix` option, e.g. `/products/{id}` for `api/products/{id}`.
     *
     * Returns null when the route lookup doesn't apply: the option isn't set, the request has no
     * matched route, or the route is outside the prefix. Those requests use getPathFromUri() instead.
     */
    private function getRouteUriWithoutPrefix(Request $request): ?string
    {
        if (null === $this->options['routePrefix']) {
            return null;
        }

        $route = $request->route();
        if (! $route instanceof Route) {
            return null;
        }

        $prefix = trim($this->options['routePrefix'], '/');
        $uri    = trim($route->uri(), '/');
        if ('' !== $prefix) {
            if ($uri !== $prefix && ! str_starts_with($uri, $prefix . '/')) {
                return null;
            }
            $uri = substr($uri, strlen($prefix));
        }

        // An optional parameter the request left out isn't part of the path, so drop its segment
        $uri = preg_replace_callback(
            '#/?\{([^}?]+)\?\}#',
            fn (array $match): string => null === $route->originalParameter($match[1]) ? '' : '/{' . $match[1] . '}',
            $uri
        );

        return '/' . ltrim($uri, '/');
    }

    /**
     * Resolve the OpenAPI path from the matched Laravel route instead of the request URI.
     *
     * Matching the URI tries every path template in the spec until one matches, whereas the
     * matched route maps straight to its path through an index. A route with no counterpart in
     * the spec returns null rather than falling back to URI matching: the route already identifies
     * the endpoint, so a URI scan could only find nothing or another endpoint's path.
     *
     * @param array<string, string> $pathParameters Filled with the path parameter values, keyed by their name in the spec
     */
    private function getPathFromRoute(Route $route, string $routeUri, string $method, array &$pathParameters): ?string
    {
        $found = $this->spec->findRoutePath($routeUri, $method);
        if (null === $found) {
            return null;
        }

        // The route and the spec may name their placeholders differently, so pair them by position
        foreach ($route->parameterNames() as $position => $name) {
            $value = $route->originalParameter($name);
            if (isset($found['names'][$position]) && null !== $value) {
                $pathParameters[$found['names'][$position]] = $value;
            }
        }

        return $found['path'];
    }

    public function validateSecurity(string $path, string $method, Request $request)
    {
        $securityRequirements = $this->spec->security($path, $method);
        if (! count($securityRequirements)) {
            return null;
        }

        $callback = $this->options['validateSecurity'];

        // Check if request has provided any credentials
        foreach ($securityRequirements as $requirement) {
            foreach ($requirement as $name => $scopes) {
                $securityScheme = $this->spec->securityScheme($name) ?? [];
                switch ($securityScheme['type'] ?? null) {
                    case 'http':
                        $authorizationHeader = $request->header('Authorization', false);
                        if ($authorizationHeader) {
                            // Remove basic or bearer
                            $token = str_replace(ucwords($securityScheme['scheme'] ?? '') . ' ', '', $authorizationHeader);
                            return $callback($request, 'http', $token, $scopes);
                        }
                        break;
                    case 'apiKey':
                        $token = false;
                        switch ($securityScheme['in'] ?? null) {
                            case 'query':
                                $token = $request->query($securityScheme['name'], false);
                                break;
                            case 'header':
                                $token = $request->header($securityScheme['name'], false);
                                break;
                            case 'cookie':
                                $token = $request->cookie($securityScheme['name'], false);
                                break;
                        }
                        if ($token) {
                            return $callback($request, 'apiKey', $token, $scopes);
                        }
                        break;
                }
            }
        }
        return $callback($request, 'error', '', []);
    }

    public function validateResponseHeaders($response, string $path, string $method): array
    {
        $result = $this->spec->validateResponseHeaders(
            $path,
            $method,
            $response->getStatusCode(),
            $response->headers->all(),
            $this->options,
            $this->formats
        );

        // Headers the spec doesn't define, when stripResponseHeaders is on
        foreach ($result['remove'] as $headerName) {
            $response->headers->remove($headerName);
        }

        return $result['errors'];
    }

    public function validateResponseBody(&$response, string $path, string $method): array
    {
        $result = $this->spec->validateResponseBody(
            $path,
            $method,
            $response->getStatusCode(),
            $this->getMediaType($response),
            (string) $response->getContent(),
            $this->options,
            $this->formats
        );

        // The body without additional properties, when stripResponse is on
        if (null !== $result['body']) {
            if ($response instanceof JsonResponse) {
                $response->setData(json_decode($result['body']));
            } else {
                $response->setContent($result['body']);
            }
        }

        return $result['errors'];
    }

    public function validateRequest(Request &$request, string $path, string $method, array $pathValues): array
    {
        $result = $this->spec->validateParameters(
            $path,
            $method,
            $pathValues,
            $request->query->all(),
            $request->headers->all(),
            $this->options,
            $this->formats
        );
        // Delimited values split by their style, and defaults when setDefaultParameters is on
        if (null !== $result['query']) {
            $request->query->replace($result['query']);
        }

        $requestBodyData = $request->isJson() ? $request->json()->all() : $request->all();
        $mediaType       = $this->getMediaType($request);

        // Check if request body is truly empty (no content was provided)
        $hasRequestBody = ! empty($request->getContent());
        if (! $hasRequestBody && $request->isJson()) {
            $requestBodyData = null;
        }

        $json = null;
        if (null !== $requestBodyData && null !== $mediaType && $this->isJsonMediaType($mediaType)) {
            // We don't know if the empty request body was an array [] or a object {}, both are decoded to [] by json_decode
            $json = empty($requestBodyData)
                ? $request->getContent()
                : json_encode($requestBodyData, JSON_PRESERVE_ZERO_FRACTION);
        }

        $form  = [];
        $files = [];
        if ('multipart/form-data' === $mediaType || 'application/x-www-form-urlencoded' === $mediaType) {
            $form = $request->all();
            foreach ($request->allFiles() as $name => $file) {
                $file = is_array($file) ? reset($file) : $file;
                if ($file instanceof UploadedFile) {
                    $files[$name] = $file->getClientMimeType();
                }
            }
        }

        $bodyErrors = $this->spec->validateRequestBody(
            $path,
            $method,
            $mediaType,
            null !== $requestBodyData,
            is_string($json) ? $json : null,
            $form,
            $files,
            $this->options,
            $this->formats
        );

        return array_merge($result['errors'], $bodyErrors);
    }

    private function setExampleResponse(Request $request, $response, string $path, string $method)
    {
        $example = $this->spec->exampleResponse($path, $method, $this->getMediaType($request));
        if (null === $example) {
            return $response;
        }

        $requestBodyData         = $request->isJson() ? $request->json()->all() : $request->all();
        $exampleResponseBodyData = $example['example'];
        if (null !== $requestBodyData && is_array($exampleResponseBodyData) && ! isset($exampleResponseBodyData[0])) {
            // If the request is a post or put, merge the request data to the example if the example is an object,
            // just to make the dummy data a bit more like in real life
            $exampleResponseBodyData = array_merge($exampleResponseBodyData, $requestBodyData);
        }

        return new JsonResponse($exampleResponseBodyData, $example['status'], [
            'Content-Type' => $example['mediaType'] . ';charset=utf-8',
        ]);
    }

    private function error(int $code, string $message, array $errors = [])
    {
        if (is_callable($this->options['errorHandler'])) {
            $response = $this->options['errorHandler']($code, $message, $errors);
            if ($response instanceof Response || $response instanceof JsonResponse) {
                return $response;
            }
        }

        $json = ['message' => $message];
        if (count($errors)) {
            $json['errors'] = $errors;
        }

        return new JsonResponse($json, $code);
    }

    private function getMediaType($message): ?string
    {
        if ($message instanceof Request) {
            $header = $message->header('Content-Type');
        } else {
            // Assume it's a Laravel Response
            $header = $message->headers->get('Content-Type');
        }

        if (! $header) {
            return null;
        }
        $contentTypeParts = preg_split('/\s*[;,]\s*/', $header);
        return mb_strtolower($contentTypeParts[0]);
    }

    private function isJsonMediaType(string $type): bool
    {
        // Allow JSON and JSON-formatted (eg: JSON-API) requests to be validated.
        return 'application/json' === $type || false !== mb_strpos($type, '+json');
    }
}
