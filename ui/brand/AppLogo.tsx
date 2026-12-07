// OpenRust mark used in place of OpenBot's logo (the PolyForm license grants
// no trademark rights). Same props as OpenBot's AppLogo so every screen works.
export type AppLogoAnimation = "none" | "blink" | "look-around" | "surprised";
export type AppLogoVariant = "production" | "dev" | "preview";

export interface AppLogoProps {
  variant: AppLogoVariant;
  animation?: AppLogoAnimation;
  interactive?: boolean;
  pointerArea?: HTMLElement | undefined;
  class?: string;
}

export function AppLogo(props: AppLogoProps) {
  return (
    <svg
      class={["app-logo", props.class].filter(Boolean).join(" ")}
      data-variant={props.variant}
      viewBox="0 0 64 64"
      aria-hidden="true"
    >
      <rect width="64" height="64" rx="15" ry="15" fill="#E8590C" />
      <path
        d="M22 47V17h12.5c6.4 0 10.5 3.6 10.5 9.2 0 4.1-2.2 7.1-5.9 8.4L45.6 47h-7.3l-5.7-11.6H28.4V47H22Zm6.4-17h5.5c3 0 4.7-1.4 4.7-3.8 0-2.5-1.7-3.9-4.7-3.9h-5.5V30Z"
        fill="#fff"
      />
    </svg>
  );
}
