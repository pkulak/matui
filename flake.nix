{
  description = "A very opinionated Matrix TUI";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      nixpkgs,
      rust-overlay,
      flake-utils,
      ...
    }:
    flake-utils.lib.eachDefaultSystem (
      system:
      let
        pkgs = import nixpkgs {
          inherit system;
          overlays = [ rust-overlay.overlays.default ];
        };
        rustToolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
        cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
        source = pkgs.lib.fileset.toSource {
          root = ./.;
          fileset = pkgs.lib.fileset.unions [
            ./assets
            ./Cargo.lock
            ./Cargo.toml
            ./src
          ];
        };
        sharedDeps = [
          rustToolchain
          pkgs.pkg-config
        ]
        ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [
          pkgs.darwin.apple_sdk.frameworks.Security
        ];
      in
      rec {
        packages = rec {

          matui = pkgs.rustPlatform.buildRustPackage {
            pname = cargoToml.package.name;
            inherit (cargoToml.package) version;
            src = source;
            cargoLock = {
              lockFile = source + "/Cargo.lock";
              outputHashes = {
                "ratatui-0.30.2" = "sha256-M4y0gZNoHn7H6eplByUWdvAFS/+8IAF2BSGUQzmTlq4=";
              };
            };
            # Won't be found by `openssl-sys` if it's in `nativeBuildInputs`.
            buildInputs = with pkgs; [ openssl aws-lc ];
            nativeBuildInputs =
              sharedDeps
              ++ (with pkgs; [
                ffmpeg
                sqlite
              ]);
            # the HTTP client won't build without CA certificates, even
            # against the tests' mock server
            nativeCheckInputs = [ pkgs.cacert ];
          };

          default = matui;
        };

        checks = {
          # its build runs the tests
          inherit (packages) matui;

          clippy = packages.matui.overrideAttrs {
            pname = "matui-clippy";
            buildPhase = "cargo clippy --all-targets --offline -- --deny warnings";
            doCheck = false;
            installPhase = "touch $out";
          };

          fmt = pkgs.runCommand "matui-fmt" { nativeBuildInputs = [ rustToolchain ]; } ''
            cd ${source}
            cargo fmt --check
            touch $out
          '';
        };

        devShells.default = pkgs.mkShell {
          buildInputs =
            sharedDeps
            ++ (with pkgs; [
              bacon
              # for the attachment tests
              ffmpeg
              openssl
              sqlite
              # for reproducing bugs against other servers
              jq
              matrix-continuwuity
              matrix-tuwunel
              tmux
            ]);
        };
      }
    );
}
