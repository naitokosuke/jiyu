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
