{self}: {
  config,
  lib,
  pkgs,
  osConfig ? null,
  ...
}: let
  inherit (import ../kdl.nix {inherit lib;}) node plain leaf flag serialize;

  cfg = config.services.subniri;
  inherit (lib) mkEnableOption mkIf mkOption types;

  system = pkgs.stdenv.hostPlatform.system;
  packages = self.packages.${system};

  configPath = "${config.xdg.configHome}/${cfg.config.target}";
  configOverridePath = "${config.xdg.configHome}/${cfg.config.overrideTarget}";

  componentDefinitions = {
    polarbar = {
      package = packages.polarbar;
      description = "Polarbar systemd service";
      bin = "polarbar";
      systemd = true;
    };
    permafrostd = {
      package = packages.permafrostd;
      description = "Permafrostd service";
      bin = "permafrostd";
      systemd = true;
    };
    avalaunch = {
      package = packages.avalaunch;
      description = "Avalaunch application launcher";
      bin = "avalaunch";
      systemd = true;
    };
    iceout = {
      package = packages.iceout;
      description = "iceout (logout) application";
    };
    frostguard = {
      package = packages.frostguard;
      description = "manual Subniri session lock application";
    };
    snowconf = {
      package = packages.snowconf;
      description = "Snowconf settings application";
    };
    fileberg = {
      package = packages.fileberg;
      description = "Fileberg file manager application";
    };
    icetop = {
      package = packages.icetop;
      description = "Icetop task manager application";
    };
    cli = {
      package = packages.subniri-cli;
      description = "Subniri CLI tool";
    };
    icepickd = {
      package = packages.icepickd;
      description = "File indexing service";
      bin = "icepickd";
      systemd = true;
    };
    thawth = {
      package = packages.thawth;
      description = "Thawth polkit authentication agent";
      bin = "thawth";
      systemd = true;
      serviceConfig.RestartPreventExitStatus = [77];
    };
  };

  mkComponentOption = name: component: {
    enable = mkOption {
      type = types.bool;
      default = true;
      description = "Whether to enable the ${component.description}.";
    };

    package = mkOption {
      type = types.package;
      default = component.package;
      description = "The ${name} package to use.";
    };
  };

  configuredComponents = lib.genAttrs (builtins.attrNames componentDefinitions) (name: cfg.${name});
  enabledComponents = lib.filterAttrs (_: component: component.enable) configuredComponents;

  systemdComponents =
    lib.filterAttrs (
      name: component:
        componentDefinitions.${name}.systemd or false
        && component.enable
    )
    enabledComponents;

  systemdComponentUnits = map (name: "${name}.service") (builtins.attrNames systemdComponents);

  soundThemePackage = cfg.settings.notifications.soundThemePackage;

  # systemd Environment= cannot reference the inherited XDG_DATA_DIRS, so prepend the sound theme
  # package's share directory in a wrapper while keeping the inherited value (or the XDG default).
  mkExecStart = name: component: let
    exe = "${component.package}/bin/${componentDefinitions.${name}.bin}";
  in
    if name == "permafrostd" && soundThemePackage != null
    then
      toString (pkgs.writeShellScript "permafrostd-with-sound-theme" ''
        export XDG_DATA_DIRS="${soundThemePackage}/share:''${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
        exec ${exe} "$@"
      '')
    else exe;

  mkService = name: component: {
    Unit = {
      Description = componentDefinitions.${name}.description;
      PartOf = ["subniri.target"];
      After = ["graphical-session.target"];
    };

    Service =
      {
        ExecStart = mkExecStart name component;
        Environment =
          lib.optionals cfg.config.enable [
            "SUBNIRI_CONFIG_FILE=${configPath}"
            "SUBNIRI_CONFIG_OVERRIDE_FILE=${configOverridePath}"
          ]
          ++ ["RUST_LOG=info"];
        Restart = "on-failure";
        RestartSec = 5;
      }
      // (componentDefinitions.${name}.serviceConfig or {});
  };

  subniriTarget = {
    Unit = {
      Description = "Subniri desktop shell";
      Wants = systemdComponentUnits;
      After = ["graphical-session.target"] ++ systemdComponentUnits;
      PartOf = ["graphical-session.target"];
    };

    Install = {
      WantedBy = ["graphical-session.target"];
    };
  };

  renderConfig = cfg: let
    inherit (cfg) settings;
    dawn =
      if settings.nightlight.useLocation
      then null
      else if settings.nightlight.dawn == null
      then "07:00"
      else settings.nightlight.dawn;
    dusk =
      if settings.nightlight.useLocation
      then null
      else if settings.nightlight.dusk == null
      then "20:00"
      else settings.nightlight.dusk;
  in
    serialize.nodes (
      [
        (plain "appearance" [(leaf "theme" settings.appearance.theme)])
        (plain "notifications" [
          (leaf "enabled" settings.notifications.enable)
          (leaf "center_layout" settings.notifications.centerLayout)
          (leaf "toast_placement" settings.notifications.toastPlacement)
          (leaf "max_visible" settings.notifications.maxVisible)
          (leaf "default_timeout_ms" settings.notifications.defaultTimeoutMs)
          (leaf "sound" settings.notifications.sound)
          (leaf "sound_theme" settings.notifications.soundTheme)
        ])
        (plain "nightlight" (
          lib.optionals settings.nightlight.enable [
            (flag "enabled")
          ]
          ++ lib.optionals settings.nightlight.useLocation [
            (flag "use_location")
          ]
          ++ [
            (leaf "debounce_ms" settings.nightlight.debounceMs)
          ]
          ++ lib.optionals (dawn != null) [
            (leaf "dawn" dawn)
          ]
          ++ lib.optionals (dusk != null) [
            (leaf "dusk" dusk)
          ]
          ++ [
            (plain "day" [
              (leaf "temperature" settings.nightlight.day.temperature)
              (leaf "brightness" settings.nightlight.day.brightness)
            ])
            (plain "night" [
              (leaf "temperature" settings.nightlight.night.temperature)
              (leaf "brightness" settings.nightlight.night.brightness)
            ])
          ]
        ))
      ]
      ++ (lib.optionals settings.homeassistant.enable [
        (plain "homeassistant" (
          [(flag "enabled")]
          ++ lib.optionals (settings.homeassistant.url != null) [
            (leaf "url" settings.homeassistant.url)
          ]
          ++ lib.optionals (settings.homeassistant.trackedDevices != []) [
            (node "tracked_devices" settings.homeassistant.trackedDevices [])
          ]
        ))
      ])
      ++ (lib.optionals (settings.spotify.enable || settings.spotify.pollIntervalSeconds != 60) [
        (plain "spotify" (
          lib.optionals settings.spotify.enable [
            (flag "enabled")
          ]
          ++ [(leaf "poll_interval_seconds" settings.spotify.pollIntervalSeconds)]
        ))
      ])
      ++ [
        (plain "system_menu" (
          if settings.systemMenu.rows != null && settings.systemMenu.widgets != null
          then throw "subniri: use either systemMenu.rows or systemMenu.widgets, not both"
          else
            (map (row:
                plain "row" (map (
                    entry:
                      if entry.gap != null && entry.widget != null
                      then throw "subniri: a row entry cannot contain both widget and gap"
                      else if entry.gap != null
                      then leaf "gap" [{width = entry.gap;}]
                      else if entry.widget != null
                      then leaf "widget" ([entry.widget] ++ lib.optional (entry.width != 2) {width = entry.width;} ++ lib.optional (entry.height != 1) {height = entry.height;})
                      else throw "subniri: row entries need either widget or gap"
                  )
                  row))
              (
                if settings.systemMenu.rows == null
                then []
                else settings.systemMenu.rows
              ))
            ++ lib.optionals (settings.systemMenu.widgets != null) [
              (node "widgets" settings.systemMenu.widgets [])
            ]
        ))
      ]
      ++ lib.optionals cfg.avalaunch.enable [
        (plain "launcher" (
          lib.optionals (settings.launcher.providers != []) [
            (node "providers" settings.launcher.providers [])
          ]
          ++ [
            (plain "fuzzy_search" [
              (leaf "min_chars" settings.launcher.fuzzy_search.min_chars)
              (leaf "short_query_chars" settings.launcher.fuzzy_search.short.chars)
              (leaf "short_max_distance" settings.launcher.fuzzy_search.short.distance)
              (leaf "medium_query_chars" settings.launcher.fuzzy_search.medium.chars)
              (leaf "medium_max_distance" settings.launcher.fuzzy_search.medium.distance)
              (leaf "long_max_distance" settings.launcher.fuzzy_search.long.distance)
            ])
          ]
        ))
      ]
      ++ lib.optionals (settings.fileberg.favorites != [] || settings.fileberg.roots != [] || settings.fileberg.transfer_durability != "auto") [
        (plain "fileberg" (
          lib.optionals (settings.fileberg.transfer_durability != "auto") [
            (leaf "transfer_durability" settings.fileberg.transfer_durability)
          ]
          ++ lib.optionals (settings.fileberg.favorites != []) [
            (node "favorites" settings.fileberg.favorites [])
          ]
          ++ lib.optionals (settings.fileberg.roots != []) [
            (plain "roots" (map (root:
              plain "root" [
                (leaf "path" root.path)
                (leaf "label" root.label)
                (leaf "icon" root.icon)
              ])
            settings.fileberg.roots))
          ]
        ))
      ]
      ++ lib.optionals cfg.icepickd.enable [
        (plain "indexing" [
          (flag "enabled")
        ])
      ]
    );

  # Subniri is built from its own pinned nixpkgs, but GPU drivers come from the
  # system (/run/opengl-driver) and are dlopen()ed into the running program.
  # glibc and libgcc_s are already loaded from Subniri's nixpkgs by then, so a
  # driver built against newer ones fails to load and wgpu finds no adapter.
  # Fail evaluation here instead of crash-looping after the switch.
  graphicsDriver =
    if osConfig != null && (osConfig.hardware.graphics.enable or false)
    then osConfig.hardware.graphics.package
    else pkgs.mesa;
  driverRuntime = {
    glibc = graphicsDriver.stdenv.cc.libc.version or null;
    gcc = graphicsDriver.stdenv.cc.cc.version or null;
  };
  runtimeIncompatibilities = runtime:
    lib.filter (l: driverRuntime.${l} != null && lib.versionOlder runtime.${l} driverRuntime.${l}) ["glibc" "gcc"];
  # Components whose package (overridden packages without the passthru are
  # skipped) loads an older C runtime than the driver needs.
  incompatibleComponents = lib.filterAttrs (_: c: c.bad != []) (lib.mapAttrs (_: component: let
      runtime = component.package.passthru.subniriRuntime or null;
    in {
      inherit runtime;
      bad =
        if runtime == null
        then []
        else runtimeIncompatibilities runtime;
    })
    enabledComponents);
  describeRuntime = bad: versions: lib.concatMapStringsSep ", " (l: "${l} ${versions.${l}}") bad;
  runtimeAssertions = [
    {
      assertion = incompatibleComponents == {};
      message = let
        sample = lib.head (lib.attrValues incompatibleComponents);
      in ''
        services.subniri: ${lib.concatStringsSep ", " (lib.attrNames incompatibleComponents)}
        ${
          if lib.length (lib.attrNames incompatibleComponents) == 1
          then "is"
          else "are"
        } built against an older C runtime (${describeRuntime sample.bad sample.runtime})
        than the system graphics driver ${graphicsDriver.name} (${describeRuntime sample.bad driverRuntime}).
        The driver would fail to load and the GUI programs would crash on start.
        Update the subniri input to a revision built on the same or a newer
        nixpkgs release than the system, or build subniri with the system nixpkgs
        (inputs.subniri.inputs.nixpkgs.follows = "nixpkgs"; no binary cache hits).
      '';
    }
  ];

  nightlightSettingType = types.submodule {
    options = {
      temperature = mkOption {
        type = types.ints.between 1000 10000;
        description = "Color temperature in Kelvin.";
      };

      brightness = mkOption {
        type = types.float;
        description = "Screen brightness multiplier, between 0.1 and 1.0.";
      };
    };
  };
in {
  options.services.subniri =
    (lib.mapAttrs mkComponentOption componentDefinitions)
    // {
      enable = mkEnableOption "Subniri desktop shell";

      systemd.enable = mkOption {
        type = types.bool;
        default = true;
        description = "Whether to enable systemd services for Subniri components.";
      };

      config = {
        enable = mkOption {
          type = types.bool;
          default = true;
          description = "Whether Home Manager should generate Subniri's KDL config file.";
        };

        target = mkOption {
          type = types.str;
          default = "subniri/config.kdl";
          description = "Path below XDG_CONFIG_HOME for the generated Subniri config file.";
        };

        overrideTarget = mkOption {
          type = types.str;
          default = "subniri/config.override.kdl";
          description = "Mutable path below XDG_CONFIG_HOME used for live settings that override the generated config.";
        };
      };

      settings = {
        appearance.theme = mkOption {
          type = types.enum ["light" "dark"];
          default = "light";
          description = "Shared colour scheme for Subniri interfaces.";
        };

        notifications = {
          enable = mkOption {
            type = types.bool;
            default = true;
            description = "Whether to show the notification bell and toast popups. Notification storage remains enabled.";
          };

          centerLayout = mkOption {
            type = types.enum ["newest-first" "grouped-by-app"];
            default = "newest-first";
            description = "How to arrange notifications in the notification center.";
          };

          toastPlacement = mkOption {
            type = types.enum ["focused-output" "bar-output" "all-outputs"];
            default = "focused-output";
            description = "Which outputs should display notification toast popups.";
          };

          maxVisible = mkOption {
            type = types.ints.between 1 10;
            default = 3;
            description = "Maximum number of notification toast popups visible at once.";
          };

          defaultTimeoutMs = mkOption {
            type = types.ints.between 1 600000;
            default = 5000;
            description = "Toast timeout in milliseconds when the sender requests the default timeout.";
          };

          sound = mkOption {
            type = types.bool;
            default = true;
            description = "Whether to play notification sounds. Master switch for sound-file hints and themed sounds.";
          };

          soundTheme = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "XDG sound theme used for themed notification sounds. null auto-detects an installed theme (the user's GTK sound theme, then freedesktop, then any installed theme); a name explicitly overrides detection. Use sound = false to disable playback.";
          };

          soundThemePackage = mkOption {
            type = types.nullOr types.package;
            default = null;
            example = lib.literalExpression "pkgs.sound-theme-freedesktop";
            description = "Package providing sound themes under share/sounds. When set, its share directory is prepended to the XDG_DATA_DIRS of the permafrostd user service, so its themes are available to auto-detection and explicit soundTheme names. Requires the systemd integration.";
          };
        };

        nightlight = {
          enable = mkOption {
            type = types.bool;
            default = false;
            description = "Whether to enable the nightlight integration.";
          };

          useLocation = mkOption {
            type = types.bool;
            default = false;
            description = "Whether to use location data for dawn and dusk.";
          };

          dawn = mkOption {
            type = types.nullOr types.str;
            default = null;
            example = "07:00";
            description = "Time when nightlight switches to day settings. Defaults to 07:00 when useLocation is false.";
          };

          dusk = mkOption {
            type = types.nullOr types.str;
            default = null;
            example = "20:00";
            description = "Time when nightlight switches to night settings. Defaults to 20:00 when useLocation is false.";
          };

          day = mkOption {
            type = nightlightSettingType;
            default = {
              temperature = 6500;
              brightness = 1.0;
            };
            description = "Daytime nightlight settings.";
          };

          night = mkOption {
            type = nightlightSettingType;
            default = {
              temperature = 2500;
              brightness = 0.7;
            };
            description = "Nighttime nightlight settings.";
          };

          debounceMs = mkOption {
            type = types.ints.between 0 10000;
            default = 500;
            description = "Debounce delay for gamma table changes, in milliseconds.";
          };
        };

        homeassistant = {
          enable = mkOption {
            type = types.bool;
            default = false;
            description = "Whether to enable the Home Assistant integration.";
          };

          url = mkOption {
            type = types.nullOr types.str;
            default = null;
            example = "http://homeassistant.local:8123";
            description = "URL of the Home Assistant instance.";
          };

          trackedDevices = mkOption {
            type = types.listOf types.str;
            default = [];
            description = "Home Assistant entity IDs to keep active in Subniri (legacy option name).";
          };
        };

        spotify = {
          enable = mkOption {
            type = types.bool;
            default = false;
            description = "Whether to enable the Spotify integration.";
          };

          clientId = mkOption {
            type = types.either (types.enum [""]) (types.strMatching "[0-9a-fA-F]{32}");
            default = "";
            example = "0123456789abcdef0123456789abcdef";
            description = "Deprecated and ignored. Pair Spotify through snowconf; no user-defined client ID is needed.";
          };

          pollIntervalSeconds = mkOption {
            type = types.ints.between 5 3600;
            default = 60;
            description = "Recovery refresh interval while Spotify push is disconnected. Legacy values below 60 are clamped to 60. Healthy push uses a slow 15-minute safety reconciliation; server cooldowns always take precedence.";
          };
        };

        systemMenu.widgets = mkOption {
          type = types.nullOr (types.listOf types.str);
          default =
            if cfg.settings.systemMenu.rows == null
            then ["battery"]
            else null;
          defaultText = lib.literalExpression ''if systemMenu.rows == null then ["battery"] else null'';
          description = "Legacy widget list, arranged in rows of two. Do not combine with systemMenu.rows. Home Assistant entity IDs are accepted. An explicit empty list keeps the menu empty.";
        };

        systemMenu.rows = mkOption {
          type = types.nullOr (types.listOf (types.listOf (types.submodule {
            options = {
              widget = mkOption {
                type = types.nullOr types.str;
                default = null;
              };
              width = mkOption {
                type = types.ints.between 1 4294967295;
                default = 2;
              };
              height = mkOption {
                type = types.ints.between 1 4294967295;
                default = 1;
              };
              gap = mkOption {
                type = types.nullOr (types.ints.between 1 4294967295);
                default = null;
              };
            };
          })));
          default = null;
          description = "Spatial quick-tile rows. Null uses the default widget list; an explicit empty list keeps the menu empty. Entries contain widget/width/height or gap. Empty lists preserve empty rows. Tall tiles push obstructed tiles rightwards.";
          example = [
            [
              {
                widget = "nightlight";
                width = 4;
                height = 2;
              }
            ]
            [
              {gap = 4;}
              {
                widget = "wifi";
                width = 1;
              }
            ]
          ];
        };

        fileberg.transfer_durability = mkOption {
          type = types.enum ["auto" "durable" "buffered"];
          default = "auto";
          description = ''
            Fileberg transfer durability policy. Auto uses buffered writes only for
            proven fixed local storage; unknown, removable, and network destinations
            are flushed before reporting completion. Durable always flushes;
            buffered never explicitly flushes and may lose completed transfers on
            power loss or unsafe removal.
          '';
        };

        fileberg.roots = mkOption {
          type = types.listOf (types.submodule {
            options = {
              path = mkOption {
                type = types.str;
                description = "Absolute or ~/ folder path.";
              };
              label = mkOption {
                type = types.str;
                description = "Folder and breadcrumb label.";
              };
              icon = mkOption {
                type = types.str;
                default = "folder";
                description = "Built-in Fileberg icon name or absolute/~/ SVG path.";
              };
            };
          });
          default = [];
          description = "Custom folder identities; deepest root wins, with custom identities overriding Git and XDG identities at the same path.";
        };

        fileberg.favorites = mkOption {
          type = types.listOf (types.enum [
            "open"
            "open-with"
            "open-window"
            "cut"
            "copy"
            "advanced-copy"
            "advanced-move"
            "advanced-copy-auto"
            "advanced-copy-durable"
            "advanced-copy-buffered"
            "advanced-move-auto"
            "advanced-move-durable"
            "advanced-move-buffered"
            "duplicate"
            "rename"
            "trash"
            "tags"
            "properties"
            "new-folder"
            "new-file"
            "paste"
            "sort"
            "view"
            "refresh"
          ]);
          default = [];
          description = "Fileberg context-menu favorite command IDs, in display order.";
        };

        launcher = {
          providers = mkOption {
            type = types.listOf (types.enum [
              "calculator"
              "applications"
              "files"
              "nix"
            ]);
            default = ["calculator" "applications" "files"];
            description = "Avalaunch providers to enable.";
          };

          fuzzy_search = let
            queryRange = chars: distance: {
              chars = mkOption {
                type = types.ints.between 1 64;
                default = chars;
                description = "Maximum number of characters in the fuzzy search query.";
              };
              distance = mkOption {
                type = types.ints.between 1 8;
                default = distance;
                description = "Maximum levenshtein distance for fuzzy search matches.";
              };
            };
          in {
            min_chars = mkOption {
              type = types.ints.between 1 32;
              default = 3;
              description = "Minimum number of characters to start fuzzy search.";
            };
            short = queryRange 4 1;
            medium = queryRange 7 2;
            long.distance = mkOption {
              type = types.ints.between 1 8;
              default = 3;
              description = "Maximum levenshtein distance for long fuzzy search matches.";
            };
          };
        };
      };
    };

  config = mkIf cfg.enable {
    warnings =
      lib.optional (cfg.settings.spotify.clientId != "")
      "services.subniri.settings.spotify.clientId is deprecated and ignored; pair through snowconf."
      ++ lib.optional (cfg.settings.spotify.pollIntervalSeconds < 60)
      "Legacy Spotify recovery intervals below 60 seconds are clamped to 60.";
    assertions =
      runtimeAssertions
      ++ [
        {
          assertion = cfg.settings.systemMenu.rows == null || cfg.settings.systemMenu.widgets == null;
          message = "services.subniri.settings.systemMenu: use either rows or the legacy widgets list, not both.";
        }
        {
          assertion = cfg.config.target != cfg.config.overrideTarget;
          message = "services.subniri.config.target and overrideTarget must be different paths.";
        }
        {
          # Mirrors config::notifications::is_valid_sound_component, which is authoritative. This
          # byte-oriented check cannot reject C1 control characters (U+0080 to U+009F).
          assertion = let
            theme = cfg.settings.notifications.soundTheme;
          in
            theme
            == null
            || (theme
              != ""
              && theme != "."
              && theme != ".."
              && !lib.hasInfix ".." theme
              && builtins.stringLength theme <= 255
              && builtins.match "[^[:cntrl:]/\\\\]*" theme != null);
          message = "services.subniri.settings.notifications.soundTheme must be null or a non-empty theme name of at most 255 bytes without path separators, \"..\", or control characters.";
        }
        {
          assertion = cfg.settings.nightlight.useLocation -> cfg.settings.nightlight.dawn == null;
          message = "services.subniri.settings.nightlight.dawn must be null when useLocation is true.";
        }
        {
          assertion = cfg.settings.nightlight.useLocation -> cfg.settings.nightlight.dusk == null;
          message = "services.subniri.settings.nightlight.dusk must be null when useLocation is true.";
        }
        {
          assertion = cfg.settings.nightlight.day.brightness >= 0.1 && cfg.settings.nightlight.day.brightness <= 1.0;
          message = "services.subniri.settings.nightlight.day.brightness must be between 0.1 and 1.0.";
        }
        {
          assertion = cfg.settings.nightlight.night.brightness >= 0.1 && cfg.settings.nightlight.night.brightness <= 1.0;
          message = "services.subniri.settings.nightlight.night.brightness must be between 0.1 and 1.0.";
        }
      ];

    home.packages = map (component: component.package) (lib.attrValues enabledComponents);

    home.sessionVariables = mkIf cfg.config.enable {
      SUBNIRI_CONFIG_FILE = configPath;
      SUBNIRI_CONFIG_OVERRIDE_FILE = configOverridePath;
    };

    xdg.configFile.${cfg.config.target} = mkIf cfg.config.enable {
      text = renderConfig cfg;
    };

    systemd.user = mkIf (cfg.systemd.enable && systemdComponents != {}) {
      services = lib.mapAttrs mkService systemdComponents;
      targets.subniri = subniriTarget;
    };
  };
}
