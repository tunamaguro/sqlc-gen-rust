{
  lib,
  pkgs,
  crane,
  rustToolchainFor,
  protobuf,
  cargoPackage ? null,
  profile ? "release",
  bin ? null,
  pname ? null,
  cargoBuildExtraArgs ? "",
  rustFlags ? null,
  doCheck ? true,
  dontStrip ? false,
}:
let
  craneLib = crane.overrideToolchain rustToolchainFor;
  rustToolchain = rustToolchainFor pkgs;

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      (craneLib.fileset.commonCargoSources ../.)
      ../src/protos
    ];
  };

  commonArgs = {
    inherit src doCheck dontStrip;
    cargoLock = ../Cargo.lock;
    nativeBuildInputs = [ protobuf ];
    strictDeps = true;

    env =
      {
        CARGO_PROFILE = profile;
      }
      // lib.optionalAttrs (rustFlags != null) {
        RUSTFLAGS = rustFlags;
      };
  };

  cargoArtifacts = craneLib.buildDepsOnly (
    commonArgs
    // {
      # Use the same package selection as the final build. Cargo unifies
      # features across the selected packages, so building deps with
      # `--workspace` yields different feature sets than the final build and
      # forces cargo to recompile shared dependencies on every source change.
      cargoExtraArgs = packageCargoExtraArgs;
      inherit cargoBuildExtraArgs;
      # Keep dev/test dependencies in the shared artifact set even when a
      # final package explicitly disables its own checks.
      doCheck = true;
    }
  );

  packageCargoExtraArgs = lib.escapeShellArgs (
    [ "--locked" ]
    ++ lib.optionals (cargoPackage != null) [
      "-p"
      cargoPackage
    ]
    ++ lib.optionals (bin != null) [
      "--bin"
      bin
    ]
  );

  crateInfo = craneLib.crateNameFromCargoToml {
    inherit (commonArgs) src;
  };

  resolvedPname =
    if pname != null then
      pname
    else if cargoPackage != null then
      cargoPackage
    else
      crateInfo.pname;

  resolvedMainProgram =
    if bin != null then
      bin
    else if cargoPackage != null then
      cargoPackage
    else
      crateInfo.pname;

  packageArgs =
    commonArgs
    // {
      inherit cargoArtifacts cargoBuildExtraArgs;
      pname = resolvedPname;
      cargoExtraArgs = packageCargoExtraArgs;
    };
in
craneLib.buildPackage (
  packageArgs
  // {
    passthru = {
      inherit
        cargoArtifacts
        commonArgs
        craneLib
        rustToolchain
        ;
      mainProgram = resolvedMainProgram;
    };

    meta.mainProgram = resolvedMainProgram;
  }
)
