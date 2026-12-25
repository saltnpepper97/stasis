{ config, lib, ... }:
let
  cfg = config.services.stasis;
in
{
  imports = [ ./options.nix ];

  options.services.stasis.extraConfig = lib.mkOption {
    type = lib.types.nullOr lib.types.lines;
    default = null;
    description = ''
      The text of `~/.config/stasis/stasis.kugi`. Without it, Home Manager
      leaves that file to you.
    '';
    example = ''
      :: version 1

      lock {
        at 5m
        run "swaylock"
      }
    '';
  };

  config = lib.mkIf cfg.enable {
    home.packages = [ cfg.package ];

    xdg.configFile."stasis/stasis.kugi" = lib.mkIf (cfg.extraConfig != null) {
      text = cfg.extraConfig;
    };

    systemd.user.services.stasis = {
      Unit = {
        Description = "Stasis idle manager for Wayland";
        PartOf = [ cfg.target ];
        After = [ cfg.target ];
      };
      Service = {
        ExecStart = lib.getExe cfg.package;
        ExecReload = "${lib.getExe cfg.package} reload";
        Restart = "on-failure";
        RestartSec = 2;
        # Stopping Stasis must leave a running locker alone.
        KillMode = "process";
        Environment = [ "PATH=${lib.makeBinPath (cfg.servicePath ++ cfg.extraPathPackages)}" ];
      }
      // lib.optionalAttrs (cfg.environmentFile != null) {
        EnvironmentFile = "-${cfg.environmentFile}";
      };
      Install.WantedBy = [ cfg.target ];
    };
  };
}
