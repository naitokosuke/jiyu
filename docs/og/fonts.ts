// Shared by the worker that draws a card and the plugin that sends it one
export const serif = "Noto Serif JP";
export const mono = "IBM Plex Mono";

export interface Card {
  title: string;
  section: string;
  host: string;
  // Only the home card has one; it also shows a sample of the URLs jiyu hands out
  tagline?: string;
}

export interface CardRequest {
  card: Card;
  // Font files as base64
  fonts: { name: string; data: string }[];
}
