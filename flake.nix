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
      checkoutRoot = ''
        jiyu_common="$(git rev-parse --path-format=absolute --git-common-dir 2>/dev/null)"
        case "$jiyu_common" in
          */.git) jiyu_root="''${jiyu_common%/.git}" ;;
          *) jiyu_root="$PWD" ;;
        esac
        unset jiyu_common
      '';
    in
    {
      packages = forAllSystems (pkgs: {
        lyren-openssl = pkgs.symlinkJoin {
          name = "jiyu-lyren-openssl";
          paths = [
            pkgs.openssl.dev
            pkgs.openssl.out
          ];
        };
      });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell ({
          packages = [
            (pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml)
            pkgs.cargo-deny
            pkgs.cargo-mutants
            pkgs.cargo-zigbuild
            pkgs.zig
            (pkgs.writeShellScriptBin "gcc" ''exec ${pkgs.stdenv.cc}/bin/cc "$@"'')
          ];
          shellHook = checkoutRoot + ''
            export CARGO_HOME="$jiyu_root/.cargo-home"
            export KANI_HOME="$jiyu_root/.kani-home"
            unset jiyu_root
          '';
        }
        // pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isDarwin {
          "CARGO_TARGET_${pkgs.stdenv.hostPlatform.rust.cargoEnvVarTarget}_LINKER" =
            pkgs.writeShellScript "system-cc" ''
              unset DEVELOPER_DIR SDKROOT
              exec /usr/bin/cc "$@"
            '';
        });

        miri = pkgs.mkShell {
          packages = [
            (pkgs.rust-bin.selectLatestNightlyWith (
              toolchain: toolchain.minimal.override { extensions = [ "miri" "rust-src" ]; }
            ))
          ];
          shellHook = checkoutRoot + ''
            export CARGO_HOME="$jiyu_root/.cargo-home"
            unset jiyu_root
          '';
        };
      });
    };
}
