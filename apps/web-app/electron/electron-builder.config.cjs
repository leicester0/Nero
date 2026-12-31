module.exports = {
  appId: "com.nero.desktop",
  productName: "Nero Desktop",
  directories: {
    output: "release",
  },
  files: ["electron/dist/**", "dist/**"],
  mac: {
    category: "public.app-category.developer-tools",
    target: ["dmg", "zip"],
  },
  win: {
    target: ["nsis", "zip"],
  },
  linux: {
    target: ["AppImage", "deb", "rpm"],
    category: "Development",
  },
};
