# Nero Halo Calm icon assets

Original selected monochrome Nero Halo Calm logo, independently drawn. No
upstream product artwork is reused in these icon raster inputs.

- icon.png: 512 RGBA desktop launch tile; icon-1024.png: 1024 RGB square launch input; logo.png: 256 RGB.
- icon.icon/ and AppIcon.icon/: existing Icon Composer layer layout, with original Halo foreground and plain background.
- web/: 16/32/192/512 PNG icons and 180 RGB apple touch input.
- extension/: 16/32/48/128 PNG and store icon; android/: adaptive foreground/background and 432 monochrome input.
- trayTemplate.png, @2x, @3x: 22/44/66 black-on-transparent menu bar templates, same intrinsic dimensions; system tinting remains the consumer responsibility.

Existing desktop recolor implementation still assumes a historical rust/slate palette and is held pending explicit UI review. Existing icon composer configurations/packaging and native rendering are not validated by this asset-only work. Upstream source provenance/license remains at repository root; no claim of original upstream artwork or endorsement.
