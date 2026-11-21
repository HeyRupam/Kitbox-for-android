import { Icon, ICONS } from "./Icon";
import type { Screen } from "../App";

/**
 * Where the nav rail goes on a phone.
 *
 * The rail is 244px of a 390px screen, so it cannot simply narrow - it has to
 * become something else. This is the floating bar the Android board draws:
 * `.raised`, radius 24, sitting above the content rather than beside it.
 *
 * Four destinations rather than the board's three. The board was drawn before
 * presets and recipes existed as screens, and burying either behind a "more"
 * sheet would hide the two features that turn a repeated chore into one tap -
 * which is the whole argument for the app. Settings is the exception: it is
 * somewhere you go once, so it lives in the header instead of spending a
 * quarter of the bar.
 */
export function BottomNav({
  screen,
  onScreen,
}: {
  screen: Screen;
  onScreen: (next: Screen) => void;
}) {
  const items: { name: Screen["name"]; label: string; icon: string }[] = [
    // The same icons the rail uses for the same places, so the two layouts
    // are the one app. Tools takes the Kitbox mark: every other glyph in the
    // set already means something here.
    { name: "home", label: "Tools", icon: ICONS.logo },
    { name: "gallery", label: "History", icon: ICONS.history },
    { name: "presets", label: "Presets", icon: ICONS.badge },
    { name: "recipes", label: "Recipes", icon: ICONS.grid },
  ];

  return (
    <nav
      className="raised bottom-nav"
      aria-label="Sections"
      style={{ borderRadius: 24, padding: 8 }}
    >
      {items.map((item) => {
        const active = screen.name === item.name;
        return (
          <button
            key={item.name}
            type="button"
            className={active ? "pressed" : undefined}
            aria-pressed={active}
            onClick={() => onScreen({ name: item.name } as Screen)}
            style={{
              // Colour and weight carry the state as well as the inset
              // shadow: a pressed trough is close to invisible at high
              // contrast, and on a phone this is the only map of the app.
              color: active ? "var(--accent)" : "var(--text-muted)",
              fontWeight: active ? 700 : 500,
            }}
          >
            <Icon path={item.icon} size={22} strokeWidth={2} />
            {item.label}
          </button>
        );
      })}
    </nav>
  );
}
