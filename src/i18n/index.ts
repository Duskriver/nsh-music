import type { Translations } from "nsh/i18n";

export { setLocale, t } from "nsh/i18n";

/** Labels that can be translated without supplying any placeholders. */
export type NoParamTranslationKey = {
  [K in keyof Translations]: keyof Translations[K] extends never ? K : never;
}[keyof Translations];
