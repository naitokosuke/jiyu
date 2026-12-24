require "action_controller/railtie"
require "action_cable/engine"

class Playground < Rails::Application
  config.root = __dir__
  config.eager_load = false
  config.consider_all_requests_local = true
  config.secret_key_base = "playground-only-not-a-secret"
  config.logger = Logger.new($stdout)
  config.action_cable.mount_path = "/cable"

  config.hosts << /.*\.localhost/

  config.action_cable.allowed_request_origins = [/\Ahttps:\/\/([a-z0-9-]+\.)+localhost\z/]
end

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

require "puma"
require "puma/configuration"
require "puma/launcher"

Puma::Launcher.new(
  Puma::Configuration.new do |puma|
    puma.app Playground
    puma.bind "tcp://127.0.0.1:3003"
  end
).run
