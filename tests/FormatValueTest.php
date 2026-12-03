<?php

use C1st\Middleware\OpenApiValidation;
use Illuminate\Http\JsonResponse;
use Illuminate\Http\Request;

test('format validators receive JSON objects as stdClass, as json_decode() makes them', function () {
    $spec = [
        'openapi' => '3.0.0',
        'info'    => ['title' => 'formats', 'version' => '1'],
        'paths'   => ['/things' => ['post' => [
            'requestBody' => ['content' => ['application/json' => ['schema' => [
                'type'       => 'object',
                'properties' => [
                    'thing'  => ['type' => 'object', 'format' => 'thing'],
                    'things' => ['type' => 'array', 'format' => 'things'],
                ],
            ]]]],
            'responses' => ['200' => ['description' => 'ok']],
        ]]],
    ];
    $received = [];
    $middleware = new OpenApiValidation($spec);
    $middleware->addFormat('object', 'thing', function ($value) use (&$received) {
        $received['thing'] = $value;
        return true;
    });
    $middleware->addFormat('array', 'things', function ($value) use (&$received) {
        $received['things'] = $value;
        return true;
    });

    $body = json_encode(['thing' => ['name' => 'a', 'tags' => ['x' => 1]], 'things' => [['id' => 1], ['id' => 2]]]);
    $request = Request::create('/things', 'POST', [], [], [], ['CONTENT_TYPE' => 'application/json'], $body);
    $response = $middleware->handle($request, fn () => new JsonResponse(null));

    expect($response->getStatusCode())->toBe(200)
        ->and($received['thing'])->toBeInstanceOf(stdClass::class)
        ->and($received['thing']->name)->toBe('a')
        ->and($received['thing']->tags)->toBeInstanceOf(stdClass::class)
        ->and($received['things'])->toBeArray()
        ->and($received['things'][1])->toBeInstanceOf(stdClass::class)
        ->and($received['things'][1]->id)->toBe(2);
});
