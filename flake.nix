{
  description = "jiyu development environment, with the Rust pinned in rust-toolchain.toml";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    { nixpkgs, rust-overlay, ... }:
    let
      systems = [
        "aarch64-darwin"
        "x86_64-darwin"
        "aarch64-linux"
        "x86_64-linux"
      ];
      forAllSystems =
        f:
        nixpkgs.lib.genAttrs systems (
          system:
          f (
            import nixpkgs {
              inherit system;
              overlays = [ rust-overlay.overlays.default ];
            }
          )
        );
    in
    {
      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = [
            (pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml)
            pkgs.cargo-deny
          ];
          # Cargo looks for subcommands in $CARGO_HOME/bin before PATH, so a
          # rustup install in ~/.cargo/bin would run its own clippy and rustfmt.
          # A cargo home of the shell's own keeps the pinned ones in use.
          shellHook = ''
            export CARGO_HOME="$PWD/.cargo-home"
          '';
        };
      });
    };
}
