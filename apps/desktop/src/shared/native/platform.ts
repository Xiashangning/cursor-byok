export type DesktopPlatform = "macos" | "linux";

export function desktopPlatform(): DesktopPlatform {
  const configured = document.documentElement.dataset.platform;
  if (configured === "macos" || configured === "linux") {
    return configured;
  }

  return /Macintosh|Mac OS X/.test(navigator.userAgent) ? "macos" : "linux";
}
