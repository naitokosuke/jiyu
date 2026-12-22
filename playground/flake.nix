{
  description = "Dev servers in several languages, for trying jiyu";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    nix-vite-plus.url = "github:ryoppippi/nix-vite-plus";
  };

  outputs =
    { nixpkgs, nix-vite-plus, ... }:
    let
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
              pkgs.rubyPackages.rails
              pkgs.rubyPackages.puma
              pkgs.rubyPackages.rackup
              pkgs.php
              pkgs.php.packages.composer
              pkgs.beamPackages.elixir
              (pkgs.python3.withPackages (
                ps: with ps; [
                  fastapi
                  uvicorn
                  websockets
                  django
                ]
              ))
            ];
            shellHook = ''
              export VP_HOME="$PWD/.vp"
              export VP_SELF_SETUP_NO_MODIFY_PATH=1
            '';
          };
        }
      );
    };
}
