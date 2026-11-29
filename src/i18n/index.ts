// Strongly typed wrapper over `nsh/i18n`.
// Translation keys, required `%{param}` arguments, and locales are generated
// from `locales/*` by `node scripts/i18n.mjs generate`.

import {
  addTranslations,
  availableLocales,
  setLocale,
  t,
} from "nsh/i18n";
import type {
  AppLocale,
  NoParamTranslationKey,
  TranslationKey,
  TranslationParams,
} from "./translations.generated";

export { addTranslations, availableLocales, setLocale, t };
export type { AppLocale, NoParamTranslationKey, TranslationKey, TranslationParams };

type UntypedT = (key: string, options?: { locale?: string; [name: string]: unknown }) => string;

/** Explicit escape hatch for dynamic translation keys loaded at run time via `addTranslations`. */
export function tDynamic(key: string, options?: { locale?: string; [name: string]: unknown }): string {
  return (t as unknown as UntypedT)(key, options);
}
