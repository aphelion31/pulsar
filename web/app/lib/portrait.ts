// Inkfolk portraits for people without a photo. Generated locally: names and emails never leave the app.
import { createAvatarDataUri } from "inkfolk";

const MAX_CACHED = 500;
const cache = new Map<string, string>();

// Same seed for the same person everywhere. The name wins; the email is used only when there is no name.
export function portraitSeed(name?: string | null, email?: string | null): string {
  const base = (name ?? "").trim() || (email ?? "").trim();
  return base.toLowerCase().slice(0, 128);
}

// Returns a data URI, or null when there is nothing to seed (createAvatar throws on an empty seed).
export function portraitDataUri(seed: string): string | null {
  if (!seed) return null;
  const hit = cache.get(seed);
  if (hit) return hit;
  if (cache.size >= MAX_CACHED) cache.clear();
  const uri = createAvatarDataUri({ style: "folk", seed, size: 96, motion: false });
  cache.set(seed, uri);
  return uri;
}
