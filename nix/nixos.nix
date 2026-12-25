{ config, lib, ... }:
let
  cfg = config.services.stasis;
in
{
  imports = [
    ./options.nix
    (lib.mkRemovedOptionModule [ "services" "stasis" "extraConfig" ] ''
      Stasis 2 only reads ~/.config/stasis/stasis.kugi. Write that file, or use
      the Home Manager module, which has services.stasis.extraConfig.
    '')
  ];

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [ cfg.package ];

    systemd.user.services.stasis = {
      description = "Stasis idle manager for Wayland";
      partOf = [ cfg.target ];
      after = [ cfg.target ];
      wantedBy = [ cfg.target ];
      path = cfg.servicePath ++ cfg.extraPathPackages;
      serviceConfig = {
        ExecStart = lib.getExe cfg.package;
        ExecReload = "${lib.getExe cfg.package} reload";
        Restart = "on-failure";
        RestartSec = 2;
        # Stopping Stasis must leave a running locker alone.
        KillMode = "process";
      }
      // lib.optionalAttrs (cfg.environmentFile != null) {
        EnvironmentFile = "-${cfg.environmentFile}";
      };
    };
  };
}
