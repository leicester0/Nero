# Held Nero Halo Calm icon assets

Original selected Nero geometry, independently drawn, exported from the exact
approved SVG. No upstream character/artwork is reused in the replaced
desktop, web, Android, extension and iOS icon raster files. The 1024 RGB input and 512 RGBA input match the
existing package paths; 16/32/192/512 web PNGs and 22/44/66 monochrome tray
templates retain source file dimensions and modes. Template pixels are black,
alpha cut-outs transparent, so system tinting may apply.

This is an asset-only experimental patch, not desktop or web activation.
No source renderer or packaging modified. The existing upstream desktop
recolor algorithm is calibrated to its former rust/slate artwork and needs
separate review before any actual native release; don't expose seven
ineffective colour controls. The iOS/AppIcon/Icon Composer, Android, extension, logo.png and
apple-touch-icon raster inputs now use the same selected original geometry.
All existing formats/dimensions/layer paths are retained. Their actual native
composition still requires device acceptance; no app package was built. The shared Nero renderer
and tray/launcher integration require independent actual OS and CSP tests.
