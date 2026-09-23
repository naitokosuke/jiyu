# A Phoenix dev server in one file, for checking what jiyu carries to and
# from one. `mix phx.new` writes about sixty files and a JavaScript build,
# and none of what matters here is in them.
#
# What matters here is what a proxy meets: Phoenix's origin check for
# WebSockets (`check_origin`, in `Phoenix.Socket.Transport`), which is the
# gate LiveView's socket and every channel go through, and whether a
# LiveView still reaches the browser once its socket is proxied.
#
# Phoenix has no host allowlist of the kind Rails and Django have. Its one
# check on where a request came from is `check_origin`, and it applies to
# the WebSocket only — a page is served to any `Host`.
#
# Port 4000 is Phoenix's own default, and free here: the playground's only
# neighbour in the 4000s is Ruby on 4567.
#
# Run it with `jiyu run -- elixir server.exs`. `mix phx.server` is not a
# registered command yet, so the explicit start is what gives it a URL; the
# mark lands on the process that listens, because `elixir` execs all the way
# through to `beam.smp` (#146, and playground/README.md says more).
#
# The first run fetches the hex packages below. They are not in the
# devShell because they are libraries rather than programs and nixpkgs does
# not carry them; `Mix.install` is how a single-file Elixir script states
# its dependencies, and it keeps what it fetches in the user's cache
# directory rather than in the playground.

Mix.install([
  {:phoenix, "~> 1.7"},
  {:phoenix_live_view, "~> 1.0"},
  {:bandit, "~> 1.0"},
  {:jason, "~> 1.4"}
])

Application.put_env(:playground, PlaygroundWeb.Endpoint,
  adapter: Bandit.PhoenixAdapter,
  http: [ip: {127, 0, 0, 1}, port: 4000],
  server: true,
  secret_key_base: String.duplicate("playground-only-not-a-secret", 3),
  live_view: [signing_salt: "playground"],
  pubsub_server: Playground.PubSub,
  render_errors: [formats: [html: PlaygroundWeb.ErrorHTML], layout: false],
  debug_errors: true,
  # Without this line every jiyu name is refused at the WebSocket with
  # `403 Forbidden`, because the default is `check_origin: true`, which
  # means "the endpoint's own `:url` host" — `localhost`, and no more.
  #
  # `mix phx.new` writes `check_origin: false` into `config/dev.exs`, so a
  # generated application happens to let jiyu's names through already.
  # That is a generated default rather than Phoenix's, and it turns the
  # check off for every origin, so this file names the origins instead.
  # `//*.localhost` is Phoenix's wildcard form and it matches any number
  # of labels (`Phoenix.Socket.Transport` compares it with
  # `String.ends_with?/2`), which is what a jiyu name needs: unlike Rails'
  # `".localhost"`, it is not limited to one label. It also covers a socket
  # opened from *another* jiyu name — a front end under one name and this
  # under another — which Rails needed a second setting for.
  check_origin: ["//*.localhost"]
)

defmodule PlaygroundWeb.ErrorHTML do
  def render(template, _assigns), do: Phoenix.Controller.status_message_from_template(template)
end

defmodule PlaygroundWeb.Layouts do
  use Phoenix.Component

  def root(assigns) do
    ~H"""
    <!DOCTYPE html>
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <meta name="csrf-token" content={Phoenix.Controller.get_csrf_token()} />
        <title>Phoenix through jiyu</title>
        <script src="/phoenix/phoenix.js"></script>
        <script src="/live_view/phoenix_live_view.js"></script>
        <script>
          const csrf = document.querySelector("meta[name='csrf-token']").getAttribute("content")
          const socket = new window.LiveView.LiveSocket("/live", window.Phoenix.Socket, {
            params: { _csrf_token: csrf }
          })
          socket.connect()
        </script>
      </head>
      <body><%= @inner_content %></body>
    </html>
    """
  end
end

defmodule PlaygroundWeb.CounterLive do
  use Phoenix.LiveView

  # The dead render — the HTML Phoenix sends before any socket exists — is
  # what proves the page is server-rendered. `ticks` only starts moving
  # once the socket is connected, so a page whose count climbs is a page
  # whose WebSocket got through the proxy.
  def mount(_params, _session, socket) do
    if connected?(socket), do: :timer.send_interval(1000, self(), :tick)

    {:ok,
     assign(socket,
       ticks: 0,
       rendered_at: Calendar.strftime(DateTime.utc_now(), "%H:%M:%S")
     )}
  end

  def handle_info(:tick, socket), do: {:noreply, update(socket, :ticks, &(&1 + 1))}

  def render(assigns) do
    ~H"""
    <h1>Phoenix through jiyu</h1>
    <p>
      Served by Phoenix <%= to_string(Application.spec(:phoenix, :vsn)) %>
      and LiveView <%= to_string(Application.spec(:phoenix_live_view, :vsn)) %>
      on Elixir <%= System.version() %>.
    </p>
    <p>Server-rendered at <%= @rendered_at %> UTC.</p>
    <p id="ticks">live ticks: <%= @ticks %></p>
    """
  end
end

defmodule PlaygroundWeb.Router do
  use Phoenix.Router
  import Plug.Conn
  import Phoenix.Controller
  import Phoenix.LiveView.Router

  pipeline :browser do
    plug :accepts, ["html"]
    plug :fetch_session
    plug :protect_from_forgery
    plug :put_root_layout, html: {PlaygroundWeb.Layouts, :root}
  end

  scope "/" do
    pipe_through :browser
    live "/", PlaygroundWeb.CounterLive, :index
  end
end

defmodule PlaygroundWeb.Endpoint do
  use Phoenix.Endpoint, otp_app: :playground

  @session_options [
    store: :cookie,
    key: "_playground_key",
    signing_salt: "playground",
    same_site: "Lax"
  ]

  socket "/live", Phoenix.LiveView.Socket,
    websocket: [connect_info: [session: @session_options]]

  # The client is served out of the hex packages themselves, so this file
  # needs neither a JavaScript build nor a CDN.
  plug Plug.Static, at: "/phoenix", from: {:phoenix, "priv/static"}
  plug Plug.Static, at: "/live_view", from: {:phoenix_live_view, "priv/static"}

  plug Plug.Session, @session_options
  plug PlaygroundWeb.Router
end

{:ok, _} =
  Supervisor.start_link(
    [{Phoenix.PubSub, name: Playground.PubSub}, PlaygroundWeb.Endpoint],
    strategy: :one_for_one
  )

Process.sleep(:infinity)
