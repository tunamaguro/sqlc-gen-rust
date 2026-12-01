{ inputs, ... }:
{
  perSystem =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    let
      mkPackage = import ../toolchain.nix { inherit inputs; };
      app = mkPackage pkgs;
      release = app.override {
        profile = "release";
        dontStrip = false;
      };

      debug = app.override {
        profile = "dev";
        dontStrip = true;
      };

      inherit (release.passthru) commonArgs craneLib;
      sqlc-gen-rust = craneLib.buildPackage (
        commonArgs
        // {
          cargoExtraArgs = "--locked --package sqlc-gen-rust --target wasm32-wasip1";
          doCheck = false;
          doNotPostBuildInstallCargoBinaries = true;
          installPhaseCommand = ''
            install -Dm644 "''${CARGO_TARGET_DIR:-target}/wasm32-wasip1/release/sqlc-gen-rust.wasm" \
              "$out/lib/sqlc-gen-rust/sqlc-gen-rust.wasm"
          '';
        }
      );

      mkFlakeApp = package: {
        type = "app";
        program = lib.getExe package;
      };
    in
    {
      packages = {
        default = sqlc-gen-rust;
        inherit debug release sqlc-gen-rust;
      };

      apps = {
        default = mkFlakeApp config.packages.debug;
        debug = mkFlakeApp config.packages.debug;
        release = mkFlakeApp config.packages.release;
      };
    };
}
