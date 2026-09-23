# A Rails dev server in one file, for checking what jiyu carries to and
# from one. A generated application would bring hundreds of files and none
# of what matters here is in them.
#
# What matters here is the middleware a proxy meets: the host allowlist
# (`config.hosts`, ActionDispatch::HostAuthorization), which turns away a
# Host header it does not know, and Action Cable's own origin check, which
# does the same for a WebSocket.

require "action_controller/railtie"
require "action_cable/engine"

class Playground < Rails::Application
  config.root = __dir__
  config.eager_load = false
  config.consider_all_requests_local = true
  config.secret_key_base = "playground-only-not-a-secret"
  config.logger = Logger.new($stdout)
  config.action_cable.mount_path = "/cable"

  # Without this, Rails turns every jiyu name away with 403.
  #
  # Its development default already holds ".localhost", but a leading dot
  # becomes `/\A(?:[a-z0-9-]+\.)?localhost\z/` — one label, and no more. A
  # jiyu name has at least two (`<branch>.<repo>.localhost`), so it never
  # matches. A regexp entry is wrapped in `\A...\z` by Rails, so it needs
  # none of its own.
  config.hosts << /.*\.localhost/

  # And without this, Action Cable refuses the WebSocket. Its own check is
  # on the `Origin`, separate from the host allowlist above, and its
  # development default names only `http://localhost:<port>` and the
  # loopback address — never an https jiyu name.
  config.action_cable.allowed_request_origins = [/https:\/\/.*\.localhost/]
end

# A generated application gets these from `app/channels`; here they are
# the two classes Action Cable looks for by name.
module ApplicationCable
  class Connection < ActionCable::Connection::Base
  end

  class Channel < ActionCable::Channel::Base
  end
end

class EchoChannel < ApplicationCable::Channel
  def subscribed
    stream_from "echo"
  end

  def say(data)
    ActionCable.server.broadcast("echo", { echo: data["said"] })
  end
end

PAGE = <<~HTML
  <!doctype html>
  <meta charset="utf-8">
  <title>Rails through jiyu</title>
  <h1>Rails through jiyu</h1>
  <p>Served by Rails #{Rails.version} on Ruby #{RUBY_VERSION}.</p>
HTML

Playground.initialize!

Playground.routes.draw do
  root to: ->(_env) { [200, { "content-type" => "text/html; charset=utf-8" }, [PAGE]] }
end

# Puma's own API rather than a Rack handler: the handler moved between
# `rack` and `rackup` and then out of Puma 8, and this does not move.
require "puma"
require "puma/configuration"
require "puma/launcher"

Puma::Launcher.new(
  Puma::Configuration.new do |puma|
    puma.app Playground
    puma.bind "tcp://127.0.0.1:3003"
  end
).run
