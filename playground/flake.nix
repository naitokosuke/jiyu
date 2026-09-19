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
              pkgs.python3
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
