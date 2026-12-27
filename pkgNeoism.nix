# Source-built workspace services. The Rune desktop is distributed as a bundle
# and runs on NixOS through the flake's neoism-runtime launcher.
{ rust-toolchain, makeRustPlatform, lib, stdenv, cmake, pkg-config, perl, cacert, util-linux, nodejs, gitMinimal, openssl, bashInteractive,
  coreutils, gcc-unwrapped, fontconfig, libGL, libgbm, dbus, zlib, vulkan-loader,
  libxkbcommon, libX11, libXcursor, libXi, libXrandr, libxcb, wayland, ... }:
let
  cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
  rustPlatform = makeRustPlatform { cargo = rust-toolchain; rustc = rust-toolchain; };
  runtimeLibraries = [ fontconfig zlib ] ++ lib.optionals stdenv.isLinux [
    (lib.getLib gcc-unwrapped) libGL libgbm dbus libxkbcommon vulkan-loader
    libX11 libXcursor libXi libXrandr libxcb wayland
  ];
in rustPlatform.buildRustPackage {
  pname = "neoism-services";
  inherit (cargoToml.workspace.package) version;
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions ([ ./Cargo.lock ./Cargo.toml ./README.md
      ./.cargo/config.toml
      ./vendor/blaze-compat
      # Rust's offline product reference embeds content from the pinned submodule.
      ./vendor/neoism-docs
      ./neoism-agent/openapi/v2.json
      ./neoism-frontend/interactive-artifacts
    ] ++ map (member: ./. + "/${member}") cargoToml.workspace.members);
  };
  cargoLock.lockFile = ./Cargo.lock;
  postPatch = ''
    # PTY completion tests need interactive Bash, not the sandbox's /bin/sh.
    for test in remote_pty_io terminal_completion terminal_directory_change; do
      substituteInPlace "neoism-workspace-daemon/tests/$test.rs" \
        --replace-fail /bin/bash ${bashInteractive}/bin/bash
    done
    # The prompt hooks publish snapshots before the completion worker can run.
    substituteInPlace neoism-workspace-daemon/src/terminal_completion.rs \
      --replace-fail /bin/rm ${coreutils}/bin/rm \
      --replace-fail /bin/mv ${coreutils}/bin/mv \
      --replace-fail /bin/bash ${bashInteractive}/bin/bash
    substituteInPlace neoism-workspace-daemon/src/shell_environment.rs \
      --replace-fail /bin/bash ${bashInteractive}/bin/bash \
      --replace-fail /bin/sleep ${coreutils}/bin/sleep \
      --replace-fail /usr/bin/printf ${coreutils}/bin/printf \
      --replace-fail /usr/bin/env ${coreutils}/bin/env
    substituteInPlace neoism-workspace-daemon/src/sessions.rs \
      --replace-fail /usr/bin/env ${coreutils}/bin/env
  '';
  cargoBuildFlags = [ "-p" "neoism-workspace-daemon" "-p" "neoism-agent" ];
  cargoTestFlags = [ "-p" "neoism-workspace-daemon" "-p" "neoism-agent" ];
  nativeBuildInputs = [ cmake pkg-config perl util-linux nodejs rustPlatform.bindgenHook ];
  # Exercise real repository operations instead of letting integration tests
  # skip their Git-dependent cases in Nix's restricted build environment.
  nativeCheckInputs = [ gitMinimal ];
  buildInputs = runtimeLibraries ++ [ openssl ];
  runtimeDependencies = runtimeLibraries;
  CARGO_PROFILE_RELEASE_DEBUG = "0";
  CARGO_PROFILE_RELEASE_LTO = "thin";
  CARGO_PROFILE_RELEASE_CODEGEN_UNITS = "16";
  SSL_CERT_FILE = "${cacert}/etc/ssl/certs/ca-bundle.crt";
  preCheck = ''
    # Nix's default /homeless-shelter is deliberately absent. Service identity
    # tests need an existing home, isolated from the invoking user's state.
    export HOME="$NIX_BUILD_TOP/check-home"
    mkdir -p "$HOME"
    git --version
  '';
  installPhase = ''
    runHook preInstall
    mkdir -p $out/bin
    for binary in neoism-workspace-daemon neoism-agent; do
      candidate="target/release/$binary"
      if [ ! -f "$candidate" ]; then candidate="target/${stdenv.hostPlatform.rust.rustcTarget}/release/$binary"; fi
      install -m755 "$candidate" "$out/bin/$binary"
    done
    runHook postInstall
  '';
  meta = {
    description = "Neoism workspace daemon and Agent CLI";
    homepage = cargoToml.workspace.package.homepage;
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
    mainProgram = "neoism-workspace-daemon";
  };
}
