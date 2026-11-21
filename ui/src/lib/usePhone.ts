import { useEffect, useState } from "react";

/**
 * Is this a phone-shaped window?
 *
 * The same 840px the stylesheet uses for `.workspace` and `.panel`, because
 * two breakpoints that are meant to agree will eventually not. Anything the
 * CSS can decide on its own is left to the CSS; this is only for the places
 * where a phone needs different *elements* rather than different rules - the
 * nav rail becoming a bottom bar, the category list becoming a row of chips.
 *
 * A media query rather than a user setting, so a foldable that opens gets the
 * wide layout without being asked.
 */
export function usePhone(): boolean {
  const [phone, setPhone] = useState(
    () => typeof window !== "undefined" && window.matchMedia("(max-width: 839px)").matches,
  );

  useEffect(() => {
    const mq = window.matchMedia("(max-width: 839px)");
    const onChange = (e: MediaQueryListEvent) => setPhone(e.matches);
    mq.addEventListener("change", onChange);
    setPhone(mq.matches);
    return () => mq.removeEventListener("change", onChange);
  }, []);

  return phone;
}
