import { cn } from "@/lib/utils";

/**
 * Minimal replacement for `the original external UI` Typography component.
 */
export function Typography({
  children,
  className,
  style,
  displayFont,
}: {
  children: React.ReactNode;
  className?: string;
  style?: React.CSSProperties;
  displayFont?: boolean;
}) {
  return (
    <span
      className={cn(displayFont && "font-ui", className)}
      style={style}
    >
      {children}
    </span>
  );
}

/**
 * Minimal replacement for `the original external UI` H2 component.
 */
export function H2({
  children,
  className,
  variant,
  displayFont: _displayFont,
  ...rest
}: {
  children: React.ReactNode;
  className?: string;
  variant?: "sm" | "md" | "lg";
  displayFont?: boolean;
} & Omit<React.HTMLAttributes<HTMLHeadingElement>, 'children'>) {
  const sizeClass =
    variant === "sm"
      ? "text-base"
      : variant === "lg"
        ? "text-2xl"
        : "text-xl";

  return (
    <h2 className={cn("font-bold tracking-wide", sizeClass, className)} {...rest}>
      {children}
    </h2>
  );
}
