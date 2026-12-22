<?php

use Illuminate\Foundation\Application;
use Illuminate\Foundation\Configuration\Exceptions;
use Illuminate\Foundation\Configuration\Middleware;
use Illuminate\Foundation\Vite;
use Illuminate\Http\Request;
use Illuminate\Support\Facades\Route;

foreach (['APP_ENV' => 'local', 'APP_DEBUG' => 'true'] as $name => $value) {
    $_ENV[$name] = $_SERVER[$name] = $value;
}

foreach (['bootstrap/cache', 'storage/framework/views', 'storage/framework/cache', 'storage/logs'] as $dir) {
    @mkdir(dirname(__DIR__).'/'.$dir, 0o755, true);
}

function page(Request $request): string
{
    $rendered = date('Y-m-d H:i:s');
    $rows = [
        'Laravel' => Application::VERSION,
        'PHP' => PHP_VERSION.' ('.PHP_SAPI.')',
        'Host header' => $request->server('HTTP_HOST') ?? '(none)',
        'X-Forwarded-Proto' => $request->server('HTTP_X_FORWARDED_PROTO') ?? '(none)',
        'X-Forwarded-Host' => $request->server('HTTP_X_FORWARDED_HOST') ?? '(none)',
        'Trusting the proxy' => Request::getTrustedProxies() === [] ? 'no' : 'yes',
        'request->getScheme()' => $request->getScheme(),
        'request->getHttpHost()' => $request->getHttpHost(),
        'request->isSecure()' => $request->isSecure() ? 'true' : 'false',
        'url("/thing")' => url('/thing'),
        'route("home")' => route('home'),
        'asset("img/x.png")' => asset('img/x.png'),
        'public/hot' => hot() ?? '(absent: the Vite dev server is not running)',
    ];

    $lines = '';
    foreach ($rows as $label => $value) {
        $lines .= '<tr><th scope="row">'.e($label).'</th><td><code>'.e($value).'</code></td></tr>';
    }
    $assets = assets();

    return <<<HTML
    <!doctype html>
    <meta charset="utf-8">
    <title>Laravel through jiyu</title>
    <h1>Laravel through jiyu</h1>
    <p>Server-rendered at {$rendered}.</p>
    <table>{$lines}</table>
    {$assets}
    <p id="asset-status">The Vite asset did not run.</p>
    HTML;
}

function assets(): string
{
    return hot() === null
        ? '<!-- no public/hot, so no asset tags -->'
        : (string) app(Vite::class)(['resources/js/app.js']);
}

function hot(): ?string
{
    $file = dirname(__DIR__).'/public/hot';

    return is_file($file) ? trim((string) file_get_contents($file)) : null;
}

return Application::configure(basePath: dirname(__DIR__))
    ->withRouting(using: function () {
        Route::get('/', fn (Request $request) => response(page($request))
            ->header('content-type', 'text/html; charset=utf-8'))->name('home');
    })
    ->withMiddleware(function (Middleware $middleware) {
        if (($_SERVER['JIYU_TRUST_PROXIES'] ?? getenv('JIYU_TRUST_PROXIES')) !== '0') {
            $middleware->trustProxies(at: '*');
        }
    })
    ->withExceptions(function (Exceptions $exceptions) {
    })
    ->create();
