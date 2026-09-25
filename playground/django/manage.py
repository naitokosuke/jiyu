#!/usr/bin/env python3
"""A Django dev server in one file, for checking what jiyu carries to and
from one. A generated project would bring a package, a settings module and
a dozen files, and none of what matters here is in them.

What matters here is what a proxy meets. Django has no dev-time WebSocket
at all — no HMR, no live reload channel, nothing for a proxy to upgrade —
so what there is to check is its host allowlist (`ALLOWED_HOSTS`, which
turns a `Host` header it does not know away with a 400), its CSRF origin
check on a POST, and whether a response written a piece at a time reaches
the browser a piece at a time.

Port 8200: the playground's Python servers live in the 8000s, and 8000
(`python -m http.server`) and 8100 (FastAPI) are taken. Django's own
default is 8000, which is why it cannot have it here.
"""

import datetime
import itertools
import os
import sys
import time

import django
from django.conf import settings
from django.core.management import execute_from_command_line
from django.http import HttpResponse, StreamingHttpResponse
from django.middleware.csrf import get_token
from django.urls import path
from django.views.decorators.http import require_POST

# `ALLOWED_HOSTS = []` under `DEBUG` is not "nothing allowed": Django falls
# back to `[".localhost", "127.0.0.1", "[::1]"]`, and a leading dot there
# means any number of labels in front (`django.utils.http.is_same_domain`
# ends in `host.endswith(pattern)`). That is the opposite of Rails, whose
# leading dot allows exactly one label, and it is why a stock Django needs
# no setting at all to be reached through jiyu.
#
# Setting DJANGO_ALLOWED_HOSTS to something that leaves jiyu's names out —
# `DJANGO_ALLOWED_HOSTS=127.0.0.1` — is the case of a project that wrote
# its own list, and is how the rejection jiyu recognises is produced.
ALLOWED_HOSTS = [h for h in os.environ.get("DJANGO_ALLOWED_HOSTS", "").split(",") if h]

settings.configure(
    DEBUG=True,
    SECRET_KEY="playground-only-not-a-secret",
    ROOT_URLCONF=__name__,
    ALLOWED_HOSTS=ALLOWED_HOSTS,
    # The host check does not run by itself: it happens when something
    # asks for `request.get_host()`, and in a generated project the thing
    # that always asks is `CommonMiddleware.process_request`. These four
    # are the default middleware a generated project gets, less the three
    # that need `INSTALLED_APPS` (sessions, auth, messages), so a request
    # here meets the same checks it would there.
    MIDDLEWARE=[
        "django.middleware.security.SecurityMiddleware",
        "django.middleware.common.CommonMiddleware",
        "django.middleware.csrf.CsrfViewMiddleware",
        "django.middleware.clickjacking.XFrameOptionsMiddleware",
    ],
    INSTALLED_APPS=[],
    LOGGING_CONFIG=None,
    # Without this line, `request.is_secure()` is False behind jiyu, and
    # two things follow. `request.build_absolute_uri()` hands out `http://`
    # URLs for a page the browser is holding over https. And a POST is
    # refused with `403 CSRF verification failed. Origin checking failed`,
    # because `CsrfViewMiddleware` compares the browser's
    # `Origin: https://<name>` against the origin Django believes it is
    # serving, which it builds from `is_secure()` and so spells `http://`.
    #
    # jiyu sends `X-Forwarded-Proto: https`, and this is the setting that
    # tells Django to read it. Django deliberately ignores the header
    # until asked, because a header can be forged by anyone the proxy does
    # not sit in front of. `CSRF_TRUSTED_ORIGINS = ["https://*.localhost"]`
    # fixes the POST alone and leaves the URLs wrong.
    SECURE_PROXY_SSL_HEADER=("HTTP_X_FORWARDED_PROTO", "https"),
)

# Filled in with `%` rather than `str.format`, because the script below has
# braces of its own and every one of them would have to be doubled.
PAGE = """<!doctype html>
<meta charset="utf-8">
<title>Django through jiyu</title>
<h1>Django through jiyu</h1>
<p>Served by Django %(version)s on Python %(python)s.</p>
<p>Server-rendered at %(rendered)s.</p>
<p>request.get_host(): %(host)s</p>
<p>request.is_secure(): %(secure)s</p>
<p>request.build_absolute_uri(): %(absolute)s</p>
<form method="post" action="/echo">
  <input type="hidden" name="csrfmiddlewaretoken" value="%(csrf)s">
  <input name="said" value="hello">
  <button>post</button>
</form>
<p id="sse">events: waiting</p>
<script type="module">
  const events = new EventSource("/events")
  events.onmessage = (e) => { document.querySelector("#sse").textContent = `events: ${e.data}` }
</script>
"""


def page(request):
    return HttpResponse(
        PAGE
        % dict(
            version=django.get_version(),
            python=".".join(str(n) for n in sys.version_info[:3]),
            rendered=datetime.datetime.now().strftime("%H:%M:%S"),
            host=request.get_host(),
            secure=request.is_secure(),
            absolute=request.build_absolute_uri(),
            csrf=get_token(request),
        ),
        content_type="text/html; charset=utf-8",
    )


@require_POST
def echo(request):
    # Reaching this at all is the point: a POST from a jiyu name has to get
    # past the CSRF origin check first.
    return HttpResponse(
        f"echo {request.POST.get('said', '')}\n", content_type="text/plain; charset=utf-8"
    )


def events(request):
    def ticks():
        for n in itertools.count(1):
            yield f"data: tick {n}\n\n"
            time.sleep(1)

    # Django has no WebSocket of its own, so this is the only long-lived
    # response there is to check: each tick has to reach the browser when
    # it is written rather than at the end.
    return StreamingHttpResponse(ticks(), content_type="text/event-stream")


urlpatterns = [path("", page), path("echo", echo), path("events", events)]

if __name__ == "__main__":
    execute_from_command_line(sys.argv)
