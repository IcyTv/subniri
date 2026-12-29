{
  description = "Build a cargo workspace";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";

    flake-utils.url = "github:numtide/flake-utils";

    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    crane.url = "github:ipetkov/crane";

    nvim = {
      url = "github:IcyTv/nvim.nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  nixConfig = {
    extra-substituters = ["https://icytv.cachix.org"];
    extra-trusted-public-keys = ["icytv.cachix.org-1:epXlDqA5apfoHPIc+Z7Vx6aPN7Tsz2hzik62V5Rs5sQ="];
  };

  outputs = {
    self,
    nixpkgs,
    flake-utils,
    rust-overlay,
    crane,
    nvim,
    ...
  }: let
    overlay = final: _prev: let
      inherit (final.stdenv.hostPlatform) system;
    in {
      # Static keys, not `self.packages.${system}` wholesale: that would
      # force `system` just to produce this set's own shape, which recurses
      # back into the very fixed point still being built (confirmed via
      # infinite recursion in stdenv bootstrap). Each inherited name here is
      # its own lazy thunk, so `system` is only resolved on demand, once
      # `final` has long since finished building and reading it is safe.
      inherit
        (self.packages.${system})
        subniri-cli
        polarbar
        permafrostd
        avalaunch
        iceout
        frostguard
        snowconf
        fileberg
        icepickd
        thawth
        subniri-netmon
        ;
    };

    systems = flake-utils.lib.eachDefaultSystem (
      system: let
        pkgs = import nixpkgs {
          inherit system;
          overlays = [(import rust-overlay)];
          config.allowUnfreePredicate = pkg:
            builtins.elem (nixpkgs.lib.getName pkg) [
              "cmp-spell"
              "copilot-language-server"
            ];
        };

        inherit (pkgs) lib;

        # rust-toolchain.toml pins the nightly. The dev shell gets every listed
        # component; the Nix build only needs the minimal profile of that same
        # nightly, so it doesn't pull in rustfmt/clippy/rust-analyzer.
        toolchainChannel = (lib.importTOML ./rust-toolchain.toml).toolchain.channel;
        nightlyDate = lib.removePrefix "nightly-" toolchainChannel;
        rustToolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
        craneLib = (crane.mkLib pkgs).overrideToolchain (p: p.rust-bin.nightly.${nightlyDate}.minimal);

        # The netmon eBPF object is built with -Z build-std=core, which needs the
        # standard library sources (and their vendored dependencies).
        mkBpfToolchain = p: p.rust-bin.nightly.${nightlyDate}.minimal.override {extensions = ["rust-src"];};
        bpfCraneLib = (crane.mkLib pkgs).overrideToolchain mkBpfToolchain;

        # Separate workspace in crates/netmon-ebpf, built for bpfel-unknown-none
        # (target settings in its .cargo/config.toml). bpf-linker's LLVM must be
        # able to read the nightly's bitcode: keep their LLVM majors in step
        # when bumping the nightly (`rustc -vV`).
        netmonBpf = bpfCraneLib.buildPackage {
          pname = "netmon-ebpf";
          inherit ((lib.importTOML ./Cargo.toml).workspace.package) version;
          src = lib.fileset.toSource {
            root = ./.;
            fileset = lib.fileset.unions [
              ./Cargo.toml
              ./crates/netmon-common
              ./crates/netmon-ebpf
            ];
          };
          cargoToml = ./crates/netmon-ebpf/Cargo.toml;
          cargoLock = ./crates/netmon-ebpf/Cargo.lock;
          postUnpack = ''
            cd "$sourceRoot/crates/netmon-ebpf"
            sourceRoot="."
          '';
          cargoVendorDir = bpfCraneLib.vendorMultipleCargoDeps {
            cargoLockList = [
              ./crates/netmon-ebpf/Cargo.lock
              "${mkBpfToolchain pkgs}/lib/rustlib/src/rust/library/Cargo.lock"
            ];
          };
          cargoArtifacts = null;
          strictDeps = true;
          doCheck = false;
          doInstallCargoArtifacts = false;
          nativeBuildInputs = [pkgs.bpf-linker];
          # The object is a relocatable ELF, not an executable crane would pick up.
          installPhaseCommand = ''
            install -Dm644 target/bpfel-unknown-none/release/netmon-ebpf "$out/netmon.bpf.o"
          '';
        };

        phosphorIcons = pkgs.stdenv.mkDerivation {
          name = "phosphor-icons";

          src = pkgs.fetchzip {
            url = "https://phosphoricons.com/assets/phosphor-icons.zip";
            sha256 = "sha256-vrYPR6pzPO6b8lQI8/kY1pT8txj6KDampIg3qcgiAL8=";
            stripRoot = false;
          };

          installPhase = ''
            mkdir -p $out
            cp -r SVGs\ Flat/* $out/
          '';
        };

        filebergPreviewEnvironment = {
          FILEBERG_PDFINFO = "${pkgs.poppler-utils}/bin/pdfinfo";
          FILEBERG_PDFTOPPM = "${pkgs.poppler-utils}/bin/pdftoppm";
          FILEBERG_FFMPEG = "${pkgs.ffmpeg-headless}/bin/ffmpeg";
          FILEBERG_BWRAP = "${pkgs.bubblewrap}/bin/bwrap";
          FILEBERG_RESVG = "${pkgs.resvg}/bin/resvg";
          FILEBERG_PREVIEW_FONT = "${./crates/file-manager/assets/fonts/DMSans.ttf}";
          FILEBERG_FONTCONFIG_FILE = pkgs.makeFontsConf {fontDirectories = [pkgs.dejavu_fonts];};
        };

        waylandRuntimeLibs = with pkgs; [wayland libxkbcommon vulkan-loader];

        guiWrapArgs = runtimeLibs: [
          "--prefix"
          "LD_LIBRARY_PATH"
          ":"
          (lib.makeLibraryPath (waylandRuntimeLibs ++ runtimeLibs))
          "--set"
          "XKB_CONFIG_ROOT"
          "${pkgs.xkeyboard_config}/share/X11/xkb"
        ];

        # Shipped programs, each built as its own derivation from Cargo package
        # `package`. `wrapArgs` are applied in a thin wrapper derivation on top,
        # `buildEnv` is set for the compile, and `extraSources` lists files
        # outside the program's crate closure that the compile reads.
        programs = [
          {
            name = "subniri-cli";
            package = "cli";
            bin = "subniri";
          }
          {
            name = "polarbar";
            package = "bar";
            bin = "polarbar";
            extraSources = [./assets];
            # Runtime, not compile-time, paths: polarbar is not rebuilt when
            # iceout or snowconf change.
            wrapArgs =
              guiWrapArgs [pkgs.pipewire]
              ++ [
                "--set"
                "SPA_PLUGIN_DIR"
                "${pkgs.pipewire}/lib/spa-0.2"
                "--set"
                "SUBNIRI_ICEOUT_BIN"
                "${workspacePackages.iceout}/bin/iceout"
                "--set"
                "SUBNIRI_SNOWCONF_BIN"
                "${workspacePackages.snowconf}/bin/snowconf"
              ];
          }
          {
            name = "permafrostd";
            package = "daemon";
            bin = "permafrostd";
            wrapArgs = ["--prefix" "LD_LIBRARY_PATH" ":" (lib.makeLibraryPath [pkgs.pipewire])];
          }
          {
            name = "avalaunch";
            package = "launcher";
            bin = "avalaunch";
            wrapArgs = guiWrapArgs [];
            desktopEntry = {
              desktopName = "Avalaunch";
              genericName = "Application Launcher";
              comment = "Find and launch applications";
              categories = ["Utility"];
            };
          }
          {
            name = "iceout";
            package = "logout";
            bin = "iceout";
            wrapArgs = guiWrapArgs [];
            desktopEntry = {
              desktopName = "Iceout";
              genericName = "Logout Menu";
              comment = "Log out, suspend, restart, or shut down";
              categories = ["System"];
            };
          }
          {
            name = "frostguard";
            package = "lockscreen";
            bin = "frostguard";
            buildEnv.FROSTGUARD_PAM_VENDOR_DIR = "${pkgs.pam}/etc/pam.d";
            wrapArgs = guiWrapArgs [pkgs.pam];
            extraInstall = ''
              install -Dm644 ${./crates/lockscreen/pam/frostguard} "$out/share/pam.d/frostguard"
            '';
          }
          {
            name = "snowconf";
            package = "settings";
            bin = "snowconf";
            wrapArgs = guiWrapArgs [];
            desktopEntry = {
              desktopName = "Snowconf";
              genericName = "Subniri Settings";
              comment = "Configure the Subniri desktop";
              categories = ["Settings" "DesktopSettings"];
            };
          }
          {
            name = "fileberg";
            package = "file-manager";
            bin = "fileberg";
            wrapArgs =
              guiWrapArgs []
              ++ lib.concatLists (lib.mapAttrsToList (name: value: ["--set" name (toString value)]) filebergPreviewEnvironment);
            desktopEntry = {
              desktopName = "Fileberg";
              genericName = "File Manager";
              comment = "Browse files and folders";
              exec = "fileberg %f";
              categories = ["System" "FileTools" "FileManager"];
              mimeTypes = ["inode/directory"];
            };
          }
          {
            name = "icetop";
            package = "task-manager";
            bin = "icetop";
            wrapArgs = guiWrapArgs [];
            desktopEntry = {
              desktopName = "Icetop";
              genericName = "Task Manager";
              comment = "Monitor processes, performance, and services";
              categories = ["System" "Monitor"];
              keywords = ["process" "cpu" "memory" "gpu" "kill" "services"];
            };
          }
          {
            name = "icepickd";
            package = "indexer";
            bin = "icepickd";
          }
          {
            name = "thawth";
            package = "polkit-agent";
            bin = "thawth";
            wrapArgs = guiWrapArgs [];
          }
          {
            # Privileged helper; only useful with services.subniri.netmon (NixOS).
            name = "subniri-netmon";
            package = "netmon";
            bin = "subniri-netmon";
            buildEnv.SUBNIRI_NETMON_BPF = "${netmonBpf}/netmon.bpf.o";
            extraInstall = ''
              install -Dm644 ${./crates/netmon/dbus/de.icytv.subniri.NetMon.conf} \
                "$out/share/dbus-1/system.d/de.icytv.subniri.NetMon.conf"
              install -Dm644 ${./crates/netmon/dbus/de.icytv.subniri.NetMon.service} \
                "$out/share/dbus-1/system-services/de.icytv.subniri.NetMon.service"
            '';
          }
        ];

        src = lib.fileset.toSource {
          root = ./.;
          fileset = lib.fileset.unions [
            ./.cargo
            ./Cargo.toml
            ./Cargo.lock
            ./crates
            ./assets
          ];
        };

        # The workspace with every crate replaced by a stub; depends only on
        # the manifests, so source edits keep the dependency build cached.
        dummySrc = craneLib.mkDummySrc {inherit src;};

        # Workspace-local dependency graph, read from the manifests: crate
        # directory name -> directory names of its path dependencies.
        rootManifest = lib.importTOML ./Cargo.toml;
        workspaceDepPaths = lib.mapAttrs (_: d: d.path or null) (lib.filterAttrs (_: builtins.isAttrs) rootManifest.workspace.dependencies);
        localCrateDeps = dir: let
          manifest = lib.importTOML (./crates + "/${dir}/Cargo.toml");
          depTables = t: [(t.dependencies or {}) (t.build-dependencies or {})];
          tables = depTables manifest ++ lib.concatMap depTables (builtins.attrValues (manifest.target or {}));
          depPath = name: d:
            if !builtins.isAttrs d
            then null
            else if d.workspace or false
            then workspaceDepPaths.${name} or null
            else d.path or null;
        in
          lib.unique (lib.concatMap (t: map baseNameOf (lib.filter (p: p != null) (lib.mapAttrsToList depPath t))) tables);
        localCrateClosure = root: let
          go = seen: n:
            if builtins.elem n seen
            then seen
            else lib.foldl' go (seen ++ [n]) (localCrateDeps n);
        in
          go [] root;

        # The dummy workspace with real sources only for the program's crate
        # closure, so edits elsewhere leave this program's derivation alone.
        mkProgramSrc = p:
          pkgs.runCommand "${p.name}-src" {} (''
              cp -r --no-preserve=mode ${dummySrc} "$out"
              cp ${./Cargo.toml} "$out/Cargo.toml"
              cp ${./Cargo.lock} "$out/Cargo.lock"
              rm -rf "$out/.cargo" && cp -r --no-preserve=mode ${./.cargo} "$out/.cargo"
            ''
            + lib.concatMapStrings (crate: ''
              rm -rf "$out/crates/${crate}"
              cp -r --no-preserve=mode ${./crates + "/${crate}"} "$out/crates/${crate}"
            '') (localCrateClosure p.package)
            + lib.concatMapStrings (path: let
              rel = lib.removePrefix (toString ./. + "/") (toString path);
            in ''
              mkdir -p "$out/$(dirname ${rel})"
              rm -rf "$out/${rel}"
              cp -r --no-preserve=mode ${path} "$out/${rel}"
            '') (p.extraSources or []));

        commonArgs = {
          inherit src;
          pname = "subniri";
          inherit ((lib.importTOML ./Cargo.toml).workspace.package) version;
          strictDeps = true;
          doCheck = false;

          # rust-bindgen-hook copies NIX_CFLAGS_COMPILE into
          # BINDGEN_EXTRA_CLANG_ARGS, including a -frandom-seed derived from
          # $out. bindgen reruns when that variable changes, which would rebuild
          # it and every *-sys crate using it on top of cargoArtifacts.
          preConfigure = ''
            BINDGEN_EXTRA_CLANG_ARGS=$(sed -E 's/ -frandom-seed=[^ ]+//g' <<<"$BINDGEN_EXTRA_CLANG_ARGS")
          '';

          # Dependency artifacts and the final build must use the same package
          # selection, otherwise feature unification differs and deps rebuild.
          cargoExtraArgs = "--locked --workspace";

          nativeBuildInputs = with pkgs; [
            pkg-config
            rustPlatform.bindgenHook
          ];

          buildInputs = with pkgs; [
            fontconfig
            wayland
            libxkbcommon
            dbus
            pam
            systemd
            vulkan-headers
            pipewire
            libpulseaudio
          ];
        };

        cargoArtifacts = craneLib.buildDepsOnly (commonArgs
          // {
            inherit dummySrc;
            # The workspace build only runs `cargo build`; skip crane's extra
            # `cargo check --all-targets` pass over the dependencies.
            cargoCheckCommand = "true";
          });

        programBuilds = builtins.listToAttrs (map (p:
          lib.nameValuePair p.name (craneLib.buildPackage (commonArgs
            // {
              inherit cargoArtifacts;
              pname = p.name;
              src = mkProgramSrc p;
              cargoExtraArgs = "--locked -p ${p.package}";
              doInstallCargoArtifacts = false;
              PHOSPHOR_ICONS = "${phosphorIcons}";
            }
            // (p.buildEnv or {}))))
        programs);

        mkApplicationIcon = binName:
          pkgs.runCommand "${binName}-icons" {
            nativeBuildInputs = [pkgs.buildPackages.librsvg];
          } ''
            icon=${./assets/icons}/${binName}.svg
            install -Dm644 "$icon" "$out/share/icons/hicolor/scalable/apps/${binName}.svg"
            for size in 16 32 128 256; do
              target="$out/share/icons/hicolor/''${size}x''${size}/apps"
              mkdir -p "$target"
              rsvg-convert --width "$size" --height "$size" "$icon" \
                --output "$target/${binName}.png"
            done
            install -Dm644 ${./assets/icons/README.md} "$out/share/doc/${binName}/icons/README.md"
            install -Dm644 ${./assets/icons/LICENSE-Phosphor} "$out/share/doc/${binName}/icons/LICENSE-Phosphor"
          '';

        mkProgram = {
          name,
          bin,
          desktopEntry ? null,
          extraInstall ? "",
          wrapArgs ? null,
          ...
        }: let
          desktopItem = pkgs.makeDesktopItem ({
              name = bin;
              exec = bin;
              icon = bin;
              terminal = false;
            }
            // desktopEntry);
          applicationIcon = mkApplicationIcon bin;
        in
          pkgs.runCommand name {
            nativeBuildInputs = [pkgs.makeWrapper];
            meta.mainProgram = bin;
            # The C runtime this program loads first. A system graphics driver
            # dlopen()ed into it must not need newer glibc/libgcc_s symbols;
            # the Home Manager module asserts on this before switching.
            passthru.subniriRuntime = {
              glibc = pkgs.stdenv.cc.libc.version;
              gcc = pkgs.stdenv.cc.cc.version;
            };
          } (''
              mkdir -p "$out/bin"
            ''
            + (
              if wrapArgs == null
              then ''
                ln -s ${programBuilds.${name}}/bin/${bin} "$out/bin/${bin}"
              ''
              else ''
                makeWrapper ${programBuilds.${name}}/bin/${bin} "$out/bin/${bin}" \
                  --inherit-argv0 ${lib.escapeShellArgs wrapArgs}
              ''
            )
            + lib.optionalString (desktopEntry != null) ''
              mkdir -p "$out/share/applications"
              cp ${desktopItem}/share/applications/*.desktop "$out/share/applications/"
              cp -r ${applicationIcon}/share/icons "$out/share/"
              cp -r ${applicationIcon}/share/doc "$out/share/"
            ''
            + extraInstall);

        workspacePackages = builtins.listToAttrs (map (p: lib.nameValuePair p.name (mkProgram p)) programs);
      in {
        packages =
          workspacePackages
          // {
            default = pkgs.symlinkJoin {
              name = "subniri";
              paths = builtins.attrValues workspacePackages;
            };
          };

        checks = {
          inherit netmonBpf;
          # Build-time only, so it is not in any package's runtime closure;
          # exposed so scripts/cachix-push.sh can push the dependency cache.
          workspaceDeps = cargoArtifacts;
          netmon-vm = import ./nix/tests/netmon-vm.nix {inherit pkgs self;};
        };

        apps = {
        };

        devShells.default = pkgs.mkShell (filebergPreviewEnvironment
          // {
            RUSTFLAGS = "-C link-arg=-fuse-ld=lld";

            LD_LIBRARY_PATH = lib.makeLibraryPath (with pkgs; [
              wayland
              libxkbcommon
              fontconfig
              vulkan-loader
              libGL
            ]);
            LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";

            PHOSPHOR_ICONS = "${phosphorIcons}";

            SUBNIRI_LOG_BACKEND = "console";

            # Output of scripts/build-netmon-bpf.sh, embedded by crates/netmon.
            shellHook = ''
              export SUBNIRI_NETMON_BPF="$PWD/crates/netmon-ebpf/target/bpfel-unknown-none/release/netmon-ebpf"
            '';

            packages =
              commonArgs.buildInputs
              ++ commonArgs.nativeBuildInputs
              ++ (with pkgs; [
                rustToolchain
                bpf-linker
                cargo-hakari
                cargo-expand
                cargo-machete
                prek
                uv
                python314
                libGL
                cachix
                (nvim.lib.makeNeovimWithLanguages {
                  inherit pkgs system;
                  languages.rust = {
                    enable = true;
                    toolchain = rustToolchain;
                  };
                })
              ]);
          });
      }
    );
  in
    systems
    // {
      overlays.default = overlay;
      homeManagerModules.subniri = import ./nix/home-manager/subniri.nix {inherit self;};
      homeManagerModules.default = self.homeManagerModules.subniri;
      homeModules.subniri = self.homeManagerModules.subniri;
      nixosModules.subniri = import ./nix/nixos/subniri.nix {inherit self;};
      nixosModules.default = self.nixosModules.subniri;
    };
}
