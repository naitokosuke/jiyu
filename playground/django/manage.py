#!/usr/bin/env python3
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

ALLOWED_HOSTS = [h for h in os.environ.get("DJANGO_ALLOWED_HOSTS", "").split(",") if h]

settings.configure(
    DEBUG=True,
    SECRET_KEY="playground-only-not-a-secret",
    ROOT_URLCONF=__name__,
    ALLOWED_HOSTS=ALLOWED_HOSTS,
    MIDDLEWARE=[
        "django.middleware.security.SecurityMiddleware",
        "django.middleware.common.CommonMiddleware",
        "django.middleware.csrf.CsrfViewMiddleware",
        "django.middleware.clickjacking.XFrameOptionsMiddleware",
    ],
    INSTALLED_APPS=[],
    LOGGING_CONFIG=None,
    SECURE_PROXY_SSL_HEADER=("HTTP_X_FORWARDED_PROTO", "https"),
)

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
    return HttpResponse(
        f"echo {request.POST.get('said', '')}\n", content_type="text/plain; charset=utf-8"
    )


def events(request):
    def ticks():
        for n in itertools.count(1):
            yield f"data: tick {n}\n\n"
            time.sleep(1)

    return StreamingHttpResponse(ticks(), content_type="text/event-stream")


urlpatterns = [path("", page), path("echo", echo), path("events", events)]

if __name__ == "__main__":
    execute_from_command_line(sys.argv)
