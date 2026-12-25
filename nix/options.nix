# What the NixOS and Home Manager modules have in common.
{ lib, pkgs, ... }:
let
  inherit (lib) mkOption mkRemovedOptionModule types;
in
{
  imports = [
    (mkRemovedOptionModule [ "services" "stasis" "extraArgs" ] "Stasis 2 has no options for starting it.")
    (mkRemovedOptionModule [ "services" "stasis" "tray" "enable" ] "Stasis 2 has no tray. Bars can show its state instead.")
  ];

  options.services.stasis = {
    enable = lib.mkEnableOption "Stasis, an idle manager for Wayland";

    package = mkOption {
      type = types.package;
      description = "The Stasis package to use.";
    };

    target = mkOption {
      type = types.nonEmptyStr;
      default = "graphical-session.target";
      description = "The systemd user target that starts and stops Stasis.";
    };

    environmentFile = mkOption {
      type = types.nullOr types.str;
      default = "%h/.config/stasis/stasis.env";
      description = ''
        A file with environment variables for Stasis and the commands in its
        config. It doesn't have to exist. Set this to null to not look for one.
      '';
    };

    extraPathPackages = mkOption {
      type = types.listOf types.package;
      default = [ ];
      example = lib.literalExpression "with pkgs; [ swaylock brightnessctl ]";
      description = ''
        Packages with the programs that your config runs, such as your locker.
        Stasis can't find them otherwise, and the screen wouldn't lock.
      '';
    };

    servicePath = mkOption {
      type = types.listOf types.package;
      internal = true;
      readOnly = true;
      # sh, date, gzip for Itch games, systemctl, pw-dump and pactl.
      default = with pkgs; [
        bashInteractive
        coreutils
        gzip
        systemd
        pipewire
        pulseaudio
      ];
    };
  };
}
