{
  description = "Dev servers in several languages, for trying jiyu";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs =
    { nixpkgs, ... }:
    let
      systems = [
        "aarch64-darwin"
        "x86_64-darwin"
        "aarch64-linux"
        "x86_64-linux"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = [
            pkgs.nodejs
            pkgs.pnpm
            pkgs.bun
            pkgs.cargo
            pkgs.rustc
            pkgs.go
            pkgs.ruby
            pkgs.python3
          ];
          # `vp` comes from the Node workspace's dependencies.
          shellHook = ''
            export PATH="$PWD/node/node_modules/.bin:$PATH"
          '';
        };
      });
    };
}
