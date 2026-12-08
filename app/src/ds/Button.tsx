import { classNames as classes } from "./classNames";
// Beautiful UI atoms/Button.tsx adaptation. Source revision and MIT credit: docs/design-system.md.
import type { JSX } from 'preact';
import { forwardRef } from "preact/compat";
import { Icon, type IconName } from "./icons";
import { useDensity } from "./Density";

/** `text`: a bare inline button that reads as its text (a title that selects something); no box, inherits type. */
/** `glass`: a frosted control floating on the assistant's aurora (`assistant-glass`), quieter when `aria-pressed` is false. */
export type ButtonVariant = 'primary' | 'secondary' | 'ghost' | 'quiet' | 'danger' | 'text' | 'glass';
/** `shape="pill"`: fully rounded, with 14px icons, for controls that float in a header or a pill group. */
interface Appearance { variant?: ButtonVariant; size?: 'md' | 'sm' | 'xs' | 'bar'; typography?: 'board'; shape?: 'pill' }
export interface ButtonProps extends JSX.ButtonHTMLAttributes<HTMLButtonElement>, Appearance { busy?: boolean }
export interface ButtonLinkProps extends JSX.AnchorHTMLAttributes<HTMLAnchorElement>, Appearance {}
function buttonClasses(variant: ButtonVariant, size: string, density: string, className?: unknown, shape?: 'pill') {
  return classes('pc-btn', `pc-btn--${variant}`, `pc-btn--${size}`, `pc-btn--${density}`, shape && `pc-btn--${shape}`, className);
}

export const Button = forwardRef<HTMLButtonElement, ButtonProps>(function Button({
  variant = 'secondary', size = 'sm', type = 'button', className, children, busy, disabled, typography, shape, ...rest
}, ref) {
  const density = useDensity();
  return <button {...rest} ref={ref} type={type} disabled={disabled || busy} aria-busy={busy || rest['aria-busy']}
    className={buttonClasses(variant, size, density, classes(className, typography && `pc-btn--type-${typography}`), shape)}>{children}</button>;
});

/** Navigation remains an anchor: supports browser history, modifiers and native destinations. */
export const ButtonLink = forwardRef<HTMLAnchorElement, ButtonLinkProps>(function ButtonLink({
  variant = 'secondary', size = 'sm', className, children, typography, shape, ...rest
}, ref) {
  const density = useDensity();
  return <a {...rest} ref={ref} className={buttonClasses(variant, size, density, classes(className, typography && `pc-btn--type-${typography}`), shape)}>{children}</a>;
});
export const TextAction = forwardRef<HTMLAnchorElement, JSX.AnchorHTMLAttributes<HTMLAnchorElement> & { heading?: boolean; size?: "caption" }>(function TextAction({ className, children, heading, size, ...rest }, ref) {
  return <a {...rest} ref={ref} className={classes('pc-text-action', heading && 'pc-text-action--heading', size && `pc-text-action--${size}`, className)}>{children}</a>;
});
export const IconButton = forwardRef<HTMLButtonElement, ButtonProps & { 'aria-label': string; icon?: IconName; tone?: 'bad'; geometry?: 'board' | 'panel' }>(function IconButton({ icon, tone, geometry, children, className, ...props }, ref) {
  return <Button {...props} ref={ref} className={classes('pc-icon-button', geometry && `pc-icon-button--${geometry}`, tone && `pc-icon-button--${tone}`, className)}>
    {icon && <Icon name={icon} />}{children}
  </Button>;
});
