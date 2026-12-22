export const serif = "Noto Serif JP";
export const mono = "IBM Plex Mono";

export interface Card {
  title: string;
  section: string;
  host: string;
  tagline?: string;
}

export interface CardRequest {
  card: Card;
  fonts: { name: string; data: string }[];
}
