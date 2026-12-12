// The app's styled controls, each wrapping a base component once. Pages and
// app components compose these; they do not restyle base controls.
//
// In a terminal (`terminal`), images do not draw: icon-only controls show a
// short text label, and covers take no Cells.

import { type Accessor, type AnimatedValue, computed, context, effect, Image, lifecycle, platform, type MotionSpec, reduceMotion, signal, Text, token, untracked, View } from "nsh";
import type { JSX, ViewProps } from "nsh";
import { Button, Input, Radio, RadioGroup, Slider, Switch, Tooltip, type InputProps } from "nsh/base";
import { t } from "../../i18n";
import { selectionHaptic } from "../../platform/haptics";
import { alpha, tint } from "../../state/tint";
import { phoneLayout, touchTarget } from "../layout";
import { Icon, type IconColor, iconMotion, type IconName, SwapIcon } from "./icons";
import { lazyMotion } from "./motion";
import { regionItem } from "./regions";
import { DISTANCE, DURATION, DURATION_CLASS, EASE_CLASS, SCALE, SMOOTH_OUT } from "./tokens";
import logo from "../../../assets/icon.png";

/** The app runs in a terminal: Cells and text, no images. */
export const terminal = platform.idiom === "terminal";
const touchMin = touchTarget === 48 ? "min-h-12 min-w-12" : "min-h-11 min-w-11";

/** The focus ring every control shares (keyboard focus only, never touch taps). */
export const focusRing = "focus-visible:outline focus-visible:outline-2 focus-visible:outline-ring";

/** The keyboard's highlight on an item of a list that has the focus
 * (`createListKeys`): the focus ring, drawn by the list's choice since its
 * items are no stops of their own. */
export const keyRing = platform.idiom === "terminal" ? "bg-muted" : "outline outline-2 outline-ring";

/** What takes a press: a `Button` (a stop of Tab), or with
 * `focusable={false}` a view that takes presses with a button's role and
 * states, left to the pointer and to its list's arrow keys
 * (`createListKeys`). `Button` has no `focusable` of its own. Read once. */
export function Pressable(props: {
  focusable?: boolean;
  testID?: string;
  accessibilityLabel?: string;
  selected?: boolean;
  disabled?: boolean;
  tooltip?: JSX.Element;
  onPress: () => void;
  onMouseEnter?: () => void;
  class?: string;
  classList?: Record<string, boolean>;
  style?: ViewProps["style"];
  children?: JSX.Element;
}) {
  if (untracked(() => props.focusable) === false) {
    return (
      <View
        role="button"
        testID={props.testID}
        focusable={false}
        accessibilityLabel={props.accessibilityLabel}
        accessibilityState={{ selected: props.selected ?? false, disabled: props.disabled ?? false }}
        disabled={props.disabled ?? false}
        tooltip={props.tooltip}
        onPress={props.onPress}
        onMouseEnter={props.onMouseEnter}
        class={props.class}
        classList={props.classList}
        style={props.style}
      >
        {props.children}
      </View>
    );
  }
  return (
    <Button
      ref={regionItem()}
      testID={props.testID}
      accessibilityLabel={props.accessibilityLabel}
      selected={props.selected ?? false}
      disabled={props.disabled ?? false}
      tooltip={props.tooltip}
      onPress={props.onPress}
      onMouseEnter={props.onMouseEnter}
      class={props.class}
      classList={props.classList}
      style={props.style}
    >
      {props.children}
    </Button>
  );
}

/** The popup surface every menu, popover and tooltip-like panel shares. */
export const popupSurface = "rounded-(--radius-card) border border-border bg-popover p-1 shadow-lg";

/** A menu row: compact, the same padding, radius and states everywhere. */
export const menuItem =
  "h-8 flex-row items-center rounded-(--radius) px-2.5 hover:bg-muted focus:bg-muted active:bg-muted disabled:opacity-40";

/** How an animated layer of a control moves between its states (rest,
 * hover, press): quick, eased, still with reduced motion. */
export const LAYER = `transition ${DURATION_CLASS.fast} ${EASE_CLASS.out} motion-reduce:transition-none`;

/** How a control, or a layer of it, presses in and settles back on a
 * firm physical spring; still with reduced motion. */
const PRESS = `transition ${EASE_CLASS.springPress} motion-reduce:transition-none`;

/** How a wash or a colour comes and goes: quicker than a press. */
const WASH = `transition ${DURATION_CLASS.instant} ${EASE_CLASS.out} motion-reduce:transition-none`;

/** A whole button pressed: a little smaller, not on reduced motion. */
const PRESSED = `active:scale-[${SCALE.pressSoft}] disabled:active:scale-100 motion-reduce:active:scale-100`;

/** A label coming in after it changed (affectui's label morph, without its
 * blur): up a little from below as it fades in. */
const LABEL_IN: MotionSpec = {
  keyframes: { opacity: [0, 1], translateY: [DISTANCE.small, 0] },
  duration: DURATION.slow,
  easing: SMOOTH_OUT,
};

/** A hint bubble: shown by the desktops while the pointer rests on a
 * control, and as the keyboard focus reaches it. */
export function Hint(props: { label: string }) {
  return (
    <Tooltip class="rounded-(--radius) bg-popover px-2 py-1 shadow-md" placement="right">
      <Text class="text-xs font-medium text-popover-foreground">{props.label}</Text>
    </Tooltip>
  );
}

export interface IconButtonProps {
  name: IconName;
  /** What it does: screen readers say it, a terminal shows it. */
  label: string;
  /** A terminal's shorter label (default `label`). */
  short?: string;
  /** Points (default 18). */
  size?: number;
  /** The button's square hit area in the phone layout. */
  touchSize?: number;
  /** A toggle that is on: drawn in the primary color, on a soft disc of it. */
  pressed?: boolean;
  /** The color while `pressed`, instead of the primary color and the dot
   * (Liked's red heart). */
  pressedColor?: IconColor;
  /** While `pressed`, the colour of what plays (`state/tint`), not the
   * primary. */
  tinted?: boolean;
  disabled?: boolean;
  /** Shows `label` in a tooltip (for icons whose meaning is not obvious). */
  hint?: boolean;
  /** Selected (a navigation destination): screen readers say so. */
  selected?: boolean;
  /** A visible count. Include its meaning and value in `label`. */
  count?: number;
  /** Whether its popup is open. */
  expanded?: boolean;
  onPress?: () => void;
}

/** A borderless icon button: brighter on hover, primary while `pressed`. */
export function IconButton(props: IconButtonProps) {
  const size = () => props.size ?? 18;
  const extent = () => phoneLayout() ? Math.max(props.touchSize ?? touchTarget, size() + 16) : size() + 16;
  const item = regionItem();
  if (terminal) {
    return (
      <Button
        ref={item}
        accessibilityLabel={props.label}
        accessibilityState={props.expanded === undefined ? undefined : { expanded: props.expanded }}
        disabled={props.disabled ?? false}
        selected={props.selected ?? false}
        onPress={props.onPress}
        class="px-1 focus:bg-muted disabled:opacity-50"
      >
        <Text class={props.pressed ? "font-bold text-primary" : "text-foreground"}>[{props.short ?? props.label}]</Text>
      </Button>
    );
  }
  const color = (): IconColor => (props.pressed ? (props.pressedColor ?? "primary") : "foreground");
  // On, with the primary's look (not a colour of its own, as Liked's heart).
  const on = () => (props.pressed ?? false) && !props.pressedColor;
  const hover = iconMotion();
  return (
    <Button
      ref={item}
      accessibilityLabel={props.label}
      accessibilityState={props.expanded === undefined ? undefined : { expanded: props.expanded }}
      disabled={props.disabled ?? false}
      selected={props.selected ?? false}
      onPress={props.onPress}
      onMouseEnter={() => !props.disabled && hover.play(props.name)}
      tooltip={props.hint && !phoneLayout() ? <Hint label={props.label} /> : undefined}
      class={`group relative items-center justify-center rounded-full disabled:opacity-30 ${focusRing}`}
      style={{ width: extent(), height: extent() }}
    >
      {/* Layer 1: a translucent disc that settles in under the pointer and
          deepens as it presses: whatever is behind shows through. A toggle
          that is on keeps it, in its own colour. */}
      <View
        class={`absolute inset-0 rounded-full ${PRESS} group-active:scale-[${SCALE.press}] ${
          on() ? "bg-primary/15 opacity-100 scale-100" : `bg-foreground/10 opacity-0 scale-[${SCALE.enter}] group-hover:scale-100 group-hover:opacity-100 group-active:bg-foreground/15 group-disabled:opacity-0`
        }`}
        style={on() && props.tinted ? { backgroundColor: alpha(tint(), 0.18) } : undefined}
      />
      {/* Layer 2: the glyph brightens (its drawing morphs, `iconMotion`), then
          sinks as it presses; a new glyph swaps in (`SwapIcon`). */}
      <View
        class={`${PRESS} group-active:scale-[${SCALE.press}] group-disabled:scale-100 ${
          props.pressed ? "opacity-100" : "opacity-70 group-hover:opacity-100"
        }`}
      >
        <View style={hover.style}>
          <SwapIcon name={props.name} t={hover.t()} size={size()} color={color()} hex={props.pressed && props.tinted && !props.pressedColor ? alpha(tint(), 0.95) : undefined} />
        </View>
      </View>
      <If when={props.count != null}>
        <View accessibilityElementsHidden class="pointer-events-none absolute -right-0.5 top-0 min-w-4 items-center rounded-full bg-primary px-0.5">
          <Text class="text-xs font-semibold tabular-nums text-primary-foreground">{props.count}</Text>
        </View>
      </If>
    </Button>
  );
}

/** The round play / pause button, `size` across. */
/** `quiet`: no border or shadow, a faint disc (Now Playing, where the music
 * light leads). */
export function PlayButton(props: {
  playing: boolean;
  size?: number;
  disabled?: boolean;
  tinted?: boolean;
  quiet?: boolean;
  /** `false`: no stop of Tab (a card's, in a list the arrow keys move
   * through). */
  focusable?: boolean;
  onPress: () => void;
}) {
  const size = () => props.size ?? 36;
  const label = () => (props.playing ? t("player.pause") : t("player.play"));
  if (terminal) {
    return (
      <Pressable focusable={props.focusable} accessibilityLabel={label()} disabled={props.disabled ?? false} onPress={props.onPress} class="px-1 focus:bg-muted disabled:opacity-50">
        <Text class="font-bold text-primary">[{label()}]</Text>
      </Pressable>
    );
  }
  const hover = iconMotion();
  return (
    <Pressable
      focusable={props.focusable}
      accessibilityLabel={label()}
      disabled={props.disabled ?? false}
      onPress={props.onPress}
      onMouseEnter={() => !props.disabled && hover.play(props.playing ? "pause" : "play")}
      class={`group items-center justify-center overflow-hidden rounded-full ${props.quiet ? "" : "bg-background/80 shadow-md hover:shadow-lg active:shadow-sm"} ${PRESS} ${PRESSED} disabled:opacity-40 ${focusRing}`}
      style={{ width: size(), height: size(), ...(props.tinted || props.quiet ? { backgroundColor: alpha(tint(), props.quiet ? 0.08 : 0.16) } : {}) }}
    >
      {/* A shade that comes in on hover and deepens as it presses. */}
      <View class={`absolute inset-0 rounded-full bg-foreground opacity-0 ${WASH} group-hover:opacity-10 group-active:opacity-15 group-disabled:opacity-0`} />
      <View class={`${PRESS} group-active:scale-[${SCALE.press}] group-disabled:scale-100`}>
        <SwapIcon name={props.playing ? "pause" : "play"} t={hover.t()} size={size() * 0.4} color="foreground" hex={props.tinted ? tint() : undefined} />
      </View>
    </Pressable>
  );
}

/** A labeled button: `primary` for the one emphasized commitment of an
 * area, `outline` (default) for the others. */
export function ActionButton(props: {
  label: string;
  accessibilityLabel?: string;
  variant?: "primary" | "outline" | "destructive";
  size?: "large";
  fill?: boolean;
  icon?: IconName;
  disabled?: boolean;
  onPress: () => void;
}) {
  const primary = () => props.variant === "primary";
  const destructive = () => props.variant === "destructive";
  const item = regionItem();
  if (terminal) {
    return (
      <Button ref={item} accessibilityLabel={props.accessibilityLabel ?? props.label} disabled={props.disabled ?? false} onPress={props.onPress} class="px-1 focus:bg-muted disabled:opacity-50">
        <Text class={primary() ? "font-bold text-primary" : "text-foreground"}>[{props.label}]</Text>
      </Button>
    );
  }
  // A new label comes in (not the first: that one just shows). Made with
  // the first new label.
  const label = lazyMotion();
  let shown = untracked(() => props.label);
  effect(() => {
    const now = props.label;
    if (now === shown) return;
    shown = now;
    if (!untracked(reduceMotion)) void label.play(LABEL_IN);
  });
  return (
    <Button
      ref={item}
      accessibilityLabel={props.accessibilityLabel}
      disabled={props.disabled ?? false}
      onPress={props.onPress}
      class={`group ${props.size === "large" ? "h-12" : phoneLayout() ? touchMin : "h-9"} ${props.fill ? "min-w-0 flex-1 " : ""}${props.icon ? "flex-row gap-2 " : ""}items-center justify-center overflow-hidden rounded-full px-5 ${PRESS} ${PRESSED} disabled:opacity-40 ${focusRing} ${
        primary() ? "bg-foreground shadow-sm hover:shadow-md" : "border border-border bg-secondary hover:border-muted-foreground"
      }`}
    >
      {/* A wash that comes in over the button on hover and deepens as it
          presses. */}
      <View
        class={`absolute inset-0 rounded-full opacity-0 ${WASH} group-hover:opacity-10 group-active:opacity-15 group-disabled:opacity-0 ${
          primary() ? "bg-background" : "bg-foreground"
        }`}
      />
      <If when={props.icon}>
        {(icon) => <SwapIcon name={icon()} size={18} color={primary() ? "background" : "foreground"} />}
      </If>
      <Text class={`text-sm font-bold ${primary() ? "text-background" : destructive() ? "text-destructive" : "text-foreground"}`} style={label.style}>
        {props.label}
      </Text>
    </Button>
  );
}

/** A labeled single-line field for forms. */
export function FormField(props: {
  label: string;
  value: string;
  hideLabel?: boolean;
  placeholder?: string;
  keyboardType?: InputProps["keyboardType"];
  maxLength?: number;
  onChange: (value: string) => void;
  onSubmit?: () => void;
  onPaste?: InputProps["onPaste"];
  disabled?: boolean;
}) {
  return (
    <View class="gap-1.5">
      <If when={!props.hideLabel}>
        <Text class="text-sm font-medium text-foreground">{props.label}</Text>
      </If>
      <Input
        accessibilityLabel={props.label}
        value={props.value}
        placeholder={props.placeholder}
        keyboardType={props.keyboardType}
        maxLength={props.maxLength}
        autoCapitalize="none"
        autoCorrect={false}
        readonly={props.disabled}
        returnKeyType="done"
        onChange={({ value }) => props.onChange(value)}
        onSubmit={props.onSubmit}
        pasteBehavior={props.onPaste ? "report" : "insert"}
        onPaste={props.onPaste}
        class={`${phoneLayout() ? touchMin : "min-h-9"} w-full rounded-(--radius) border border-border bg-secondary px-3 text-base text-foreground focus:border-ring ${focusRing}`}
        style={{ placeholderColor: token("muted-foreground"), caretColor: token("primary") }}
      />
    </View>
  );
}

/** A quiet text button for a link that leaves the app (the `link` role):
 * underlined on hover, pressed in as a whole. */
export function TextLink(props: { label: string; onPress: () => void; small?: boolean; class?: string }) {
  return (
    <Button
      role="link"
      onPress={props.onPress}
      class={`group self-start rounded-sm ${PRESS} ${PRESSED} active:opacity-70 ${focusRing} ${props.class ?? ""}`}
    >
      <Text class={`font-semibold text-primary hover:underline ${props.small ? "text-xs" : "text-sm"}`}>{props.label}</Text>
    </Button>
  );
}

/** Whether the page still needs its covers, including during a transition. */
export const PageArtwork = context<Accessor<boolean>>(() => true);

/** An item's image, square (or round for an artist), with a glyph while it
 * has none. Sized by `size` (points) or by `class` (`w-full max-w-52`). In a
 * terminal it takes no Cells. `liked` is Liked Songs' own cover, a red heart
 * tile for the Liked Songs collection. */
export function Cover(props: {
  src: string;
  size?: number;
  round?: boolean;
  cardRadius?: boolean;
  liked?: boolean;
  fallback?: IconName;
  class?: string;
}) {
  if (terminal) return <View class="hidden" />;
  const pageArtwork = PageArtwork();
  const showArtwork = computed(() => pageArtwork() && lifecycle() !== "background");
  const failedSrc = signal("");
  const showImage = computed(() => !!props.src && !props.liked);
  const showFallback = computed(() => !showImage() || failedSrc() === props.src);
  const glyph = () => (props.size ? Math.max(16, props.size * 0.42) : 72);
  return (
    <View
      class={`shrink-0 items-center justify-center overflow-hidden ${props.liked ? "bg-liked" : "bg-secondary"} ${
        props.round ? "rounded-full" : props.cardRadius ? "rounded-(--radius-card)" : "rounded-md"
      } ${props.size ? "" : "aspect-square w-full"} ${props.class ?? ""}`}
      style={props.size ? { width: props.size, height: props.size } : {}}
    >
      <If when={showArtwork()}>
        <If when={showFallback()}>
          <Icon
            name={props.liked ? "heartFilled" : (props.fallback ?? "music")}
            size={props.liked ? glyph() : props.size ? Math.max(16, props.size * 0.4) : 40}
            color={props.liked ? "liked-foreground" : "muted-foreground"}
          />
        </If>
        <If when={showImage()}>
          <Image
            src={props.src}
            accessibilityElementsHidden
            class="absolute inset-0 object-cover"
            onError={() => failedSrc.set(props.src)}
          />
        </If>
      </If>
    </View>
  );
}

/** A slider (position, volume): a track with a filled range and a thumb
 * that shows on hover, focus and drag. */
export function BarSlider(props: {
  label: string;
  value: number;
  min?: number;
  max: number;
  step?: number;
  showThumb?: boolean;
  disabled?: boolean;
  /** The range in the colour of what plays (`state/tint`). */
  tinted?: boolean;
  /** Thin and faint, for where something else leads (Now Playing). */
  quiet?: boolean;
  class?: string;
  onChange: (value: number) => void;
  onChangeEnd: (value: number) => void;
  /** Where the range ends, 0..1, as an animated value that moves natively
   * (the position while it plays): the range follows it on the compositor,
   * every display frame, with no JS and nothing redrawn, and `value` need
   * only change when its screen-reader value should. */
  fill?: AnimatedValue;
}) {
  const fill = props.fill;
  // The range drawn natively from `fill` (not in a terminal, which draws
  // its own slider of glyphs). The slider's own range stays for its
  // layout and states, transparent.
  const drawn = !!fill && !terminal;
  return (
    <Slider
      accessibilityLabel={props.label}
      value={props.value}
      min={props.min ?? 0}
      max={props.max}
      step={props.step ?? 0}
      disabled={props.disabled ?? false}
      class={props.class}
      trackClass={phoneLayout() ? `group ${props.showThumb ? touchMin : "h-11"} justify-center` : props.showThumb ? "group h-8 justify-center" : "group h-5 justify-center"}
      // The range fills the track, so both share one centre line.
      // One height at rest and on hover (the taller one): it never jumps.
      indicatorClass={`rounded-full ${props.quiet ? "h-1.5 bg-foreground/8" : "h-2 bg-foreground/12"}`}
      rangeClass={`h-full rounded-full ${props.quiet ? "bg-foreground/35" : "bg-foreground/55"} disabled:bg-muted-foreground ${drawn ? "opacity-0" : ""}`}
      thumbClass={`size-3 rounded-full bg-foreground shadow-sm transition-transform ${DURATION_CLASS.fast} ${EASE_CLASS.out} data-dragging:scale-150 disabled:opacity-50 motion-reduce:transition-none motion-reduce:data-dragging:scale-100 ${focusRing} ${
        phoneLayout() || props.showThumb ? "" : "opacity-0 group-hover:opacity-100 focus-visible:opacity-100 data-dragging:opacity-100"
      }`}
      rangeStyle={
        props.tinted && !props.disabled && !drawn
          ? { backgroundImage: `linear-gradient(90deg, ${alpha(tint(), props.quiet ? 0.2 : 0.3)}, ${alpha(tint(), props.quiet ? 0.4 : 0.6)})` }
          : undefined
      }
      onChange={({ value }) => typeof value === "number" && props.onChange(value)}
      onChangeEnd={({ value }) => typeof value === "number" && props.onChangeEnd(value)}
    >
      {drawn ? (
        // Over the indicator (the track centres it), presses going through.
        <View class="pointer-events-none absolute inset-0 justify-center">
          <NativeRange fill={fill} quiet={props.quiet} disabled={props.disabled} tinted={props.tinted} />
        </View>
      ) : undefined}
    </Slider>
  );
}

/** The range of a `BarSlider` with `fill`, as its classes draw it: a pill
 * from the start to `fill` of the width, in `bg-foreground/55` (`/35`
 * quiet; `muted-foreground` disabled) and, tinted, the cover's gradient
 * over it, spread over the range as `linear-gradient(90deg, ..)` is.
 *
 * Moved, not drawn: a pill as wide as the track slides in from the left
 * (`translate`, its round end the range's), clipped by the track (its
 * round start), and the gradient is squeezed to the range from the pill's
 * end (`scale` about the right). The compositor moves both every display
 * frame from `fill`; nothing is redrawn as it plays (a canvas drawn from
 * it was rasterized again each frame). Only the colours and the width run
 * JS, when they change. */
function NativeRange(props: { fill: AnimatedValue; quiet?: boolean; disabled?: boolean; tinted?: boolean }) {
  const width = signal(0);
  const fill = props.fill;
  return (
    <View
      class={`w-full overflow-hidden rounded-full ${props.quiet ? "h-1.5" : "h-2"}`}
      onLayout={(e) => width.set(e.bounds.size.width)}
    >
      <View
        class={`absolute inset-0 overflow-hidden rounded-full ${
          props.disabled ? "bg-muted-foreground" : props.quiet ? "bg-foreground/35" : "bg-foreground/55"
        }`}
        // Out of sight until the track has a width to slide along.
        style={{ opacity: width() > 0 ? 1 : 0, translate: fill.mul(width()).sub(width()) }}
      >
        <If when={props.tinted && !props.disabled}>
          <View
            class="absolute inset-0"
            style={{
              backgroundImage: `linear-gradient(90deg, ${alpha(tint(), props.quiet ? 0.2 : 0.3)}, ${alpha(tint(), props.quiet ? 0.4 : 0.6)})`,
              transformOrigin: "right center",
              scale: [fill, 1],
            }}
          />
        </If>
      </View>
    </View>
  );
}

/** A section's title. */
export function SectionTitle(props: { children: JSX.Element; class?: string }) {
  return (
    <Text role="header" class={`text-xl font-bold text-foreground ${props.class ?? ""}`}>
      {props.children}
    </Text>
  );
}

/** A toggle switch for immediate preferences in Settings. */
export function SettingSwitch(props: {
  checked: boolean;
  label: string;
  disabled?: boolean;
  onChange: (checked: boolean) => void;
}) {
  if (terminal) {
    return (
      <Switch
        checked={props.checked}
        disabled={props.disabled ?? false}
        accessibilityLabel={props.label}
        onChange={(e) => props.onChange(e.checked)}
        class="focus:bg-muted"
      />
    );
  }
  return (
    <Switch
      checked={props.checked}
      disabled={props.disabled ?? false}
      accessibilityLabel={props.label}
      hitSlop={phoneLayout() ? 0 : 6}
      onChange={(e) => props.onChange(e.checked)}
      class={`${phoneLayout() ? `${touchMin} items-center justify-center ` : ""}rounded-full disabled:opacity-40 ${focusRing}`}
      trackClass={`h-6 w-11 rounded-full bg-muted p-0.5 transition-colors ${DURATION_CLASS.fast} ${EASE_CLASS.out} checked:bg-foreground motion-reduce:transition-none`}
      thumbClass={`size-5 rounded-full bg-muted-foreground shadow-sm transition-transform ${DURATION_CLASS.fast} ${EASE_CLASS.smoothOut} checked:translate-x-5 checked:bg-background motion-reduce:transition-none`}
    />
  );
}

/** A single-choice segmented control built on `RadioGroup` and `Radio`. */
export function SegmentedControl<T extends string>(props: {
  label: string;
  value: T;
  options: readonly { value: T; label: string; detail?: string }[];
  disabled?: boolean;
  presentation?: "pills";
  phoneColumns?: 2;
  onChange: (value: T) => void;
}) {
  const pills = () => phoneLayout() && props.presentation === "pills";
  const grid = () => phoneLayout() && props.phoneColumns === 2;
  return (
    <RadioGroup
      accessibilityLabel={props.label}
      axis={pills() ? "horizontal" : undefined}
      class={
        terminal
          ? "flex-row flex-wrap gap-2"
          : pills()
            ? "w-full flex-row gap-1"
            : `${grid() ? "grid w-full grid-cols-2" : phoneLayout() ? "w-full flex-row" : "flex-row flex-wrap"} gap-1 rounded-(--radius-card) border border-border bg-secondary p-1`
      }
    >
      <Each of={props.options} key={(opt) => opt.value}>
        {(opt) => {
          const checked = () => props.value === opt().value;
          const a11y = () => (opt().detail ? `${opt().label} (${opt().detail})` : opt().label);
          return (
            <Radio
              checked={checked()}
              disabled={props.disabled ?? false}
              accessibilityLabel={a11y()}
              onChange={(e) => {
                if (e.checked) {
                  selectionHaptic();
                  props.onChange(opt().value);
                }
              }}
              class={
                terminal
                  ? "px-1 focus:bg-muted"
                  : `group ${phoneLayout() ? `${touchMin} ${grid() ? "" : "flex-1"}` : "min-h-8"} flex-row items-center justify-center gap-1.5 ${pills() ? "rounded-full px-2 active:opacity-75" : "rounded-(--radius-inset) px-3"} ${checked() ? "bg-foreground" : pills() ? "bg-secondary" : "hover:bg-row-hover"} py-1.5 ${LAYER} ${PRESSED} disabled:opacity-40 ${focusRing}`
              }
            >
              <Text
                class={
                  terminal
                    ? checked()
                      ? "font-bold text-primary"
                      : "text-foreground"
                    : `${phoneLayout() ? "min-w-0 shrink text-center " : ""}text-xs font-semibold ${checked() ? "text-background" : "text-muted-foreground group-hover:text-foreground"}`
                }
              >
                {opt().label}
              </Text>
              <If when={opt().detail}>
                {(detail) => (
                  <Text
                    class={
                      terminal
                        ? "text-muted-foreground"
                        : `font-mono text-[11px] ${checked() ? "text-background/70" : "text-muted-foreground/80"}`
                    }
                  >
                    {detail()}
                  </Text>
                )}
              </If>
            </Radio>
          );
        }}
      </Each>
    </RadioGroup>
  );
}

/** A titled group of settings rows in a grouped card surface. */
export function SettingGroup(props: { title: string; style?: ViewProps["style"]; children: JSX.Element }) {
  return (
    <View class={terminal ? "gap-1" : "gap-2"} style={props.style}>
      <Text role="header" class={terminal ? "font-bold text-muted-foreground" : `${phoneLayout() ? "" : "px-1 "}text-xs font-semibold uppercase tracking-wider text-muted-foreground`}>
        {props.title}
      </Text>
      <View class={terminal ? "gap-1 border border-border p-1" : "overflow-hidden rounded-(--radius-panel) border border-border bg-card"}>
        {props.children}
      </View>
    </View>
  );
}

/** One setting row with label, optional description, hairline divider, and control slot. */
export function SettingRow(props: {
  title: string;
  description?: string;
  stacked?: boolean;
  first?: boolean;
  children?: JSX.Element;
}) {
  return (
    <View>
      <If when={!props.first && !terminal}>
        <View class="mx-4 h-px bg-border" />
      </If>
      <View
        class={
          terminal
            ? props.stacked
              ? "gap-1 py-0.5"
              : "flex-row items-center justify-between gap-2 py-0.5"
            : props.stacked
              ? "gap-2.5 px-4 py-3.5"
              : "flex-row items-center justify-between gap-4 px-4 py-3.5"
        }
      >
        <View class="min-w-0 flex-1 gap-0.5">
          <Text class="text-sm font-medium text-foreground">{props.title}</Text>
          <If when={props.description}>
            {(desc) => <Text class="text-xs text-muted-foreground">{desc()}</Text>}
          </If>
        </View>
        <If when={props.children}>
          {(content) => <View class={phoneLayout() && props.stacked ? "w-full shrink-0" : "shrink-0"}>{content()}</View>}
        </If>
      </View>
    </View>
  );
}

/** The nsh-music logo, sized in points. */
export function Logo(props: { size?: number }) {
  const size = () => props.size ?? 32;
  return <Image src={logo} accessibilityElementsHidden style={{ width: size(), height: size() }} />;
}

/** A time in monospace digits. `class` takes the usual text classes (size,
 * colour, opacity, width, alignment). */
export function Digits(props: { children: string; class?: string }) {
  return <Text class={`font-mono tabular-nums ${props.class ?? ""}`}>{props.children}</Text>;
}
