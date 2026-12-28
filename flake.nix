{
  description = "Production-ready PostgreSQL operator with automated pgBackRest lifecycle management";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      supportedSystems = [ "x86_64-linux" "aarch64-linux" "aarch64-darwin" ];
      forAllSystems = f: nixpkgs.lib.genAttrs supportedSystems (system: f {
        inherit system;
        pkgs = import nixpkgs {
          inherit system;
        };
      });
    in {
      packages = forAllSystems ({ system, pkgs }: {
        keel-pg = pkgs.rustPlatform.buildRustPackage {
          pname = "keel-pg";
          version = "0.1.0";
          src = pkgs.lib.cleanSource ./.;

          cargoLock = {
            lockFile = ./Cargo.lock;
          };

          nativeBuildInputs = with pkgs; [
            pkg-config
          ];

          buildInputs = with pkgs; [
            openssl
          ] ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [
            pkgs.apple-sdk
          ];

          # Skip unit tests that rely on linux-specific sysfs/cgroups during pure Nix build
          doCheck = false;

          meta = with pkgs.lib; {
            description = "Rust operator for Keel-PG — automated PostgreSQL backup, restore, and lifecycle management for Docker";
            homepage = "https://git.vjlab.dev/vijay/keel-pg";
            license = licenses.mit;
            mainProgram = "keel";
          };
        };
        default = self.packages.${system}.keel-pg;
      });

      apps = forAllSystems ({ system, pkgs }: rec {
        keel = {
          type = "app";
          program = "${self.packages.${system}.keel-pg}/bin/keel";
          meta = {
            description = "Production-ready PostgreSQL operator with automated pgBackRest lifecycle management";
          };
        };
        default = keel;
      });

      devShells = forAllSystems ({ system, pkgs }: {
        default = pkgs.mkShell {
          nativeBuildInputs = with pkgs; [
            # Rust toolchain
            just
            python3
            cargo
            rustc
            rustfmt
            clippy
            rust-analyzer

            # Build tools
            pkg-config
            openssl

            # Runtime & test dependencies
            postgresql
            pgbackrest
            curl
          ] ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [
            pkgs.apple-sdk
          ];

          shellHook = ''
            export RUST_BACKTRACE=1
            export PGPORT=''${PGPORT:-5432}
            export PGBACKREST_STANZA=''${PGBACKREST_STANZA:-production}
            if [ -t 1 ] && [ -t 0 ]; then
              echo "🚀 keel-pg dev shell loaded"
              echo "  rustc: $(rustc --version 2>/dev/null || echo 'not installed')"
              echo "  cargo: $(cargo --version 2>/dev/null || echo 'not installed')"
              echo "  psql: $(psql --version 2>/dev/null || echo 'not installed')"
              echo "  pgbackrest: $(pgbackrest version 2>/dev/null || echo 'not installed')"
            fi
          '';
        };
      });
    };
}
