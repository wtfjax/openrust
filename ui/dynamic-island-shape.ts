const SOURCE = 'const SHAPED_WINDOW = currentDevicePlatform() === "linux";';
const SHAPED_WINDOW = 'const SHAPED_WINDOW = currentDevicePlatform() !== "darwin";';

export function dynamicIslandShape() {
  return {
    name: "openrust-dynamic-island-shape",
    enforce: "pre" as const,
    transform(code: string, id: string) {
      if (!id.replaceAll("\\", "/").endsWith("/features/dynamic-island/DynamicIslandSurface.tsx")) return null;
      const start = code.indexOf(SOURCE);
      if (start < 0 || code.indexOf(SOURCE, start + SOURCE.length) >= 0) {
        throw new Error("The OpenBot Dynamic Island shape check changed.");
      }
      return { code: code.slice(0, start) + SHAPED_WINDOW + code.slice(start + SOURCE.length), map: null };
    },
  };
}
