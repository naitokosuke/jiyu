<?php

// A Laravel application in three small files, for checking what jiyu
// carries to and from one. A `laravel new` skeleton would bring seventy-odd
// files and none of what matters here is in them; what matters is the three
// things a proxy meets, and they all live in this one.
//
// The layout is Laravel's own — `bootstrap/app.php`, `public/index.php`,
// `artisan` — because `php artisan serve` is the command a Laravel user
// types, and a check that skipped it would not be checking Laravel's dev
// server at all.
//
// The first thing a proxy meets is PHP's built-in server, which is what
// `artisan serve` runs underneath. It keeps no host allowlist of its own,
// so nothing between jiyu and Laravel turns a jiyu name away.
//
// The second is `TrustProxies`, the global middleware that decides whether
// `X-Forwarded-Proto` is believed. jiyu speaks https to the browser and
// plain http to the dev server, so without it every absolute URL Laravel
// builds comes out `http://` on a page the browser opened over https. The
// page below prints what `url()` and `route()` actually produced, so the
// difference is visible rather than argued.
//
// The third is Vite, which in Laravel is a second dev server under a second
// name. `@vite` — the `Illuminate\Foundation\Vite` invoked below — reads
// `public/hot`, a file the Vite dev server writes with its own origin in
// it, and turns that origin into the `src` of every asset tag. That origin
// is the one thing on this page jiyu does not get to rewrite, so the page
// prints it too.

use Illuminate\Foundation\Application;
use Illuminate\Foundation\Configuration\Exceptions;
use Illuminate\Foundation\Configuration\Middleware;
use Illuminate\Foundation\Vite;
use Illuminate\Http\Request;
use Illuminate\Support\Facades\Route;

// Laravel reads its settings through `env()`, which is `$_SERVER` before it
// is a `.env` file. Setting them here keeps the playground to files worth
// reading: a `.env` is gitignored everywhere else and would go missing.
foreach (['APP_ENV' => 'local', 'APP_DEBUG' => 'true'] as $name => $value) {
    $_ENV[$name] = $_SERVER[$name] = $value;
}

// A generated application ships these directories empty; Laravel only ever
// creates files inside them, so they are made here rather than committed.
// `bootstrap/cache` is not optional — the package manifest refuses to boot
// without it — and a missing `storage/logs` would hide the first exception
// behind a second one about the log file.
foreach (['bootstrap/cache', 'storage/framework/views', 'storage/framework/cache', 'storage/logs'] as $dir) {
    @mkdir(dirname(__DIR__).'/'.$dir, 0o755, true);
}

/**
 * What Laravel made of the request, as HTML.
 */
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

/**
 * The `<script>` and `<link>` tags `@vite` would emit, or a note saying why
 * there are none.
 *
 * Calling `Vite` with neither a running Vite dev server nor a built
 * manifest throws, which is right for an application and wrong for a page
 * whose job is to report.
 */
function assets(): string
{
    return hot() === null
        ? '<!-- no public/hot, so no asset tags -->'
        : (string) app(Vite::class)(['resources/js/app.js']);
}

/**
 * The origin the Vite dev server wrote into `public/hot`, if it is running.
 */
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
        // Laravel's own answer for a proxy it controls, and the line a jiyu
        // user has to add. `TrustProxies` sits first in the global stack,
        // so this is settled before any route runs.
        //
        // jiyu sends `X-Forwarded-Host` as well as `X-Forwarded-Proto`, and
        // sends no `X-Forwarded-Port`. Symfony's `Request::getPort()` then
        // looks for a port on the forwarded host, finds none, and answers
        // with the default for the scheme — so trusting the proxy is also
        // what keeps the dev server's own port out of `url()`.
        //
        // JIYU_TRUST_PROXIES=0 turns it off. That is not a setting anyone
        // should want; it is here so that the run showing what jiyu needs
        // and the run showing what happens without it are the same file.
        if (($_SERVER['JIYU_TRUST_PROXIES'] ?? getenv('JIYU_TRUST_PROXIES')) !== '0') {
            $middleware->trustProxies(at: '*');
        }
    })
    ->withExceptions(function (Exceptions $exceptions) {
        //
    })
    ->create();
