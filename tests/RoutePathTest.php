<?php

use C1st\Middleware\OpenApiValidation;
use C1st\Middleware\OpenApiValidation\Exception\PathNotFoundException;
use Illuminate\Http\Request;
use Illuminate\Routing\Route;

/**
 * @param string      $matchedUri URI the route is bound against, which provides the path parameter values
 * @param string|null $requestUri URI the middleware sees; defaults to $matchedUri
 */
function handleRoutedRequest(string $routeUri, string $matchedUri, ?string $requestUri = null): \Illuminate\Http\JsonResponse
{
    $middleware = new OpenApiValidation(json_decode(file_get_contents(getOpenapiFile()), true), [
        'missingFormatException' => false,
        'routePrefix'            => 'api',
    ]);

    $route   = (new Route('GET', $routeUri, fn () => null))->bind(Request::create($matchedUri, 'GET'));
    $request = Request::create($requestUri ?? $matchedUri, 'GET');
    $request->setRouteResolver(fn () => $route);

    return $middleware->handle($request, fn () => response()->json(['ok' => true]));
}

test('route lookup validates path parameters under their spec names', function () {
    // The request URI matches no spec path, so only the route lookup can find /path/{foo}/path/{bar}
    expect(handleRoutedRequest('api/path/{a}/path/{b}', '/api/path/100/path/200', '/unmatched')->getStatusCode())->toBe(200);

    $response = handleRoutedRequest('api/path/{a}/path/{b}', '/api/path/100/path/string', '/unmatched');

    expect($response->getStatusCode())->toBe(400);
    expect(json($response)['errors'][0])->toMatchArray(['name' => 'bar', 'in' => 'path']);
});

test('route not in the spec is not found, even when uri matching would find a path', function () {
    // URI matching strips /api/v2 and would match /path/{foo}/path/{bar}
    handleRoutedRequest('api/v2/path/{a}/path/{b}', '/api/v2/path/100/path/string');
})->throws(PathNotFoundException::class);

test('route lookup falls back to uri matching for routes outside the prefix', function () {
    $response = handleRoutedRequest('v2/path/{a}/path/{b}', '/v2/path/100/path/string');

    expect($response->getStatusCode())->toBe(400);
});

test('route lookup leaves out optional parameters the request did not fill', function () {
    expect(handleRoutedRequest('api/path/{a}/{b?}', '/api/path/aaa')->getStatusCode())->toBe(200);

    $response = handleRoutedRequest('api/path/{a}/{b?}', '/api/path/ccc');

    expect($response->getStatusCode())->toBe(400);
    expect(json($response)['errors'][0])->toMatchArray(['name' => 'foo', 'in' => 'path']);
});
