/** Geometry shared by mobile content and its loading views. */
export const PHONE_CARD_WIDTH = 148;
export const PHONE_CARD_GAP = 12;
export const PHONE_CARD_STEP = PHONE_CARD_WIDTH + PHONE_CARD_GAP;
export const PHONE_HERO_SIZE = 184;
export const PHONE_LIBRARY_COVER = 52;
export const PHONE_LIBRARY_ROW = 68;
export const PHONE_TRACK_COVER = 46;

export const phoneTrackHeight = (compact: boolean) => compact ? 48 : 60;
export const phoneTrackHeightClass = (compact: boolean) => compact ? "h-12" : "h-15";
