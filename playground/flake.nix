{
  description = "Dev servers in several languages, for trying jiyu";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    # Vite+ is not in nixpkgs yet.
    nix-vite-plus.url = "github:ryoppippi/nix-vite-plus";
  };

  outputs =
    { nixpkgs, nix-vite-plus, ... }:
    let
      # The systems nix-vite-plus builds for.
      systems = [
        "aarch64-darwin"
        "aarch64-linux"
        "x86_64-linux"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f system nixpkgs.legacyPackages.${system});
    in
    {
      devShells = forAllSystems (
        system: pkgs: {
          default = pkgs.mkShell {
            packages = [
              nix-vite-plus.packages.${system}.vp
              pkgs.nodejs
              pkgs.pnpm
              pkgs.bun
              pkgs.cargo
              pkgs.rustc
              pkgs.go
              pkgs.ruby
              # Rails is here rather than in a Gemfile so that nothing has to
              # be installed into the playground before it runs. Puma
              # because it is the server a generated Rails application uses,
              # and the one whose hijacking Action Cable is written against.
              pkgs.rubyPackages.rails
              pkgs.rubyPackages.puma
              pkgs.rubyPackages.rackup
              # Laravel is not in nixpkgs and only ever arrives through
              # Composer, so unlike Rails it cannot come from here. What
              # comes from here is the interpreter and the fetcher, and
              # `playground/laravel` names the one package it wants; see
              # its README section.
              pkgs.php
              pkgs.php.packages.composer
              # Elixir brings mix, which Phoenix is started through. Phoenix
              # itself is not here: it is not a program but a set of hex
              # packages, and the app fetches them with `Mix.install` on its
              # first run. See playground/phoenix/server.exs.
              pkgs.beamPackages.elixir
              (pkgs.python3.withPackages (
                ps: with ps; [
                  fastapi
                  uvicorn
                  # uvicorn speaks WebSocket only when one of these is here,
                  # and answers 404 on an upgrade without saying why.
                  websockets
                  # Django is here for the same reason Rails is: a check of
                  # what a proxy meets should not start with installing a
                  # framework into the playground.
                  django
                ]
              ))
            ];
            # vp sets itself up on every launch from the read-only store. Keep
            # its files inside the playground and leave shell profiles alone.
            shellHook = ''
              export VP_HOME="$PWD/.vp"
              export VP_SELF_SETUP_NO_MODIFY_PATH=1
            '';
          };
        }
      );
    };
}
