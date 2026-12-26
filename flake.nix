{
  description = "Rusty Teams, a native Microsoft Teams client";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    # The prebuilt libwebrtc that vendor/webrtc-sys links: WEBRTC_TAG in vendor/webrtc-sys-build.
    # .github/workflows/flake.yml keeps the tag in step.
    libwebrtc-x86_64-linux = {
      url = "https://github.com/livekit/rust-sdks/releases/download/webrtc-89d790b/webrtc-linux-x64-release.zip";
      flake = false;
    };
    libwebrtc-aarch64-linux = {
      url = "https://github.com/livekit/rust-sdks/releases/download/webrtc-89d790b/webrtc-linux-arm64-release.zip";
      flake = false;
    };
    libwebrtc-aarch64-darwin = {
      url = "https://github.com/livekit/rust-sdks/releases/download/webrtc-89d790b/webrtc-mac-arm64-release.zip";
      flake = false;
    };
  };

  outputs =
    { self, nixpkgs, ... }@inputs:
    let
      lib = nixpkgs.lib;
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forAllSystems = f: lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});

      macosIcon =
        pkgs:
        pkgs.runCommand "rusty-teams-icon.icns" {
          nativeBuildInputs = [ pkgs.icnsify ];
          preferLocalBuild = true;
        } ''
          mkdir -p $out
          icnsify ${./crates/app/assets/icon/teams-rust-macos-1024.png} --output $out/icon.icns
        '';

      package =
        pkgs:
        { stableMacIdentity ? false }:
        let
          inherit (pkgs) rustPlatform stdenv;
          inherit (stdenv.hostPlatform) isLinux isDarwin;
          # The libwebrtc artifact's hermetic libc++ needs clang 21 (check_clang_version in
          # vendor/webrtc-sys/build.rs). cargoBuildHook takes CC, CXX, HOST_CC and the linker
          # from the default stdenv, so it is rebuilt on the clang 21 one.
          llvm = pkgs.llvmPackages_21;
          cargoBuildHook =
            if isDarwin then
              rustPlatform.cargoBuildHook
            else
              (pkgs.callPackages "${pkgs.path}/pkgs/build-support/rust/hooks" {
                inherit (llvm) stdenv;
                rust = pkgs.callPackage "${pkgs.path}/pkgs/build-support/rust/lib" {
                  inherit (llvm) stdenv;
                  pkgsBuildHost = pkgs.pkgsBuildHost // {
                    inherit (llvm) stdenv;
                  };
                };
              }).cargoBuildHook;
          lastModified = self.lastModifiedDate or "19700101000000";
          buildDate = "${builtins.substring 0 4 lastModified}-${builtins.substring 4 2 lastModified}-${
            builtins.substring 6 2 lastModified
          }";
          # Loaded with dlopen, so the linker does not put them on the binary's runpath: the
          # window (Wayland, X11, Vulkan or EGL), the call stack (PipeWire, VA-API, DRM/GBM,
          # the X11 capture extensions) and libmpv (`mpv-unwrapped`) for in-app chat video
          # playback. packaging/linux/nfpm.yaml lists the same set.
          runtimeLibraries = lib.optionals isLinux (with pkgs; [
            vulkan-loader
            libGL
            mesa
            libgbm
            wayland
            libxkbcommon
            libpulseaudio
            alsa-lib
            libva
            libdrm
            pipewire
            libx11
            libxcb
            libxext
            libxfixes
            libxdamage
            libxrandr
            libxcomposite
            fontconfig
            glib
            mpv-unwrapped
          ]);
          buildRustPackage =
            if isLinux then
              rustPlatform.buildRustPackage.override {
                inherit (llvm) stdenv;
                inherit cargoBuildHook;
              }
            else
              rustPlatform.buildRustPackage;
          icon = macosIcon pkgs;
        in
        buildRustPackage {
          pname = "rusty-teams";
          inherit ((builtins.fromTOML (builtins.readFile ./Cargo.toml)).workspace.package) version;
          src = self;

          cargoDeps = rustPlatform.importCargoLock { lockFile = ./Cargo.lock; };
          cargoBuildFlags = [
            "-p"
            "app"
          ];
          doCheck = false;
          dontStrip = false;

          nativeBuildInputs =
            [
              pkgs.pkg-config
              pkgs.python3
              rustPlatform.bindgenHook
            ]
            ++ lib.optionals isLinux [
              pkgs.mold
            ]
            ++ lib.optionals isDarwin [
              pkgs.rcodesign
            ];
          buildInputs =
            runtimeLibraries
            ++ (with pkgs; [
              aws-lc
              freetype
              sqlite
            ]);

          # See: https://github.com/NixOS/nixpkgs/issues/395191
          NIX_CC_WRAPPER_SUPPRESS_TARGET_WARNING = "1";
          LK_CUSTOM_WEBRTC = inputs."libwebrtc-${pkgs.stdenv.hostPlatform.system}";
          # rustc refuses an empty value, null leaves the variable unset.
          MACOSX_DEPLOYMENT_TARGET = if isDarwin then "14.0" else null;

          postInstall =
            lib.optionalString isLinux ''
              install -Dm644 packaging/linux/rusty-teams.desktop $out/share/applications/rusty-teams.desktop
              mkdir -p $out/share/icons $out/share/metainfo
              cp -R packaging/linux/hicolor $out/share/icons/
              sed -e "s/@VERSION@/$version/g" -e "s/@DATE@/${buildDate}/g" \
                packaging/linux/rusty-teams.metainfo.xml.in \
                > $out/share/metainfo/io.github.danieldaeschle.RustyTeams.metainfo.xml
            ''
            + lib.optionalString isDarwin ''
              app="$out/Applications/Rusty Teams.app"
              mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

              mv "$out/bin/teams" "$app/Contents/MacOS/teams"
              ln -s "../Applications/Rusty Teams.app/Contents/MacOS/teams" \
                "$out/bin/teams"

              install -m 644 "${icon}/icon.icns" "$app/Contents/Resources/icon.icns"
              bash scripts/macos/generate-app-plist.sh \
                "$app" teams "$version" "$MACOSX_DEPLOYMENT_TARGET"
            ''
            + ''
              mkdir -p $out/share/doc/rusty-teams
              cp LICENSE $out/share/doc/rusty-teams/
              python3 .github/scripts/third_party_licenses.py $out/share/doc/rusty-teams/THIRD_PARTY_LICENSES
            '';

          postFixup = 
            lib.optionalString isLinux ''
              patchelf --add-rpath ${lib.makeLibraryPath runtimeLibraries} $out/bin/teams
            ''
            + lib.optionalString isDarwin (
            if stableMacIdentity then
              ''
                rcodesign sign \
                  --code-requirements-file scripts/macos/rusty-teams-identifier.csreq \
                  "$out/Applications/Rusty Teams.app"
              ''
            else
              ''
                rcodesign sign "$out/Applications/Rusty Teams.app"
              ''
            );

          shellHook = ''
            export LD_LIBRARY_PATH="${lib.makeLibraryPath runtimeLibraries}''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
          '';

          meta = {
            description = "A fast, native Microsoft Teams chat client";
            homepage = "https://github.com/danieldaeschle/rusty-teams";
            license = lib.licenses.mit;
            mainProgram = "teams";
            platforms = systems;
          };
        };
    in
    {
      packages = forAllSystems (pkgs: {
        default = package pkgs { };
      } // lib.optionalAttrs pkgs.stdenv.hostPlatform.isDarwin {
        stableMacIdentity = package pkgs { stableMacIdentity = true; };
      });

      overlays.default =
        final: _:
        {
          rusty-teams = package final { };
        }
        // lib.optionalAttrs final.stdenv.hostPlatform.isDarwin {
          rusty-teams-stable-mac-identity = package final { stableMacIdentity = true; };
        };
    };
}
