import React, { useEffect } from "react";
import { clsx, type ClassValue } from "clsx";
import { twMerge } from "tailwind-merge";

export function cn(...inputs: ClassValue[]) {
  return twMerge(clsx(inputs));
}

export function AlchimistLogo({ className }: { className?: string }) {
  return (
    <svg
      viewBox="0 0 36 36"
      fill="none"
      aria-hidden="true"
      className={cn("h-8 w-8 shrink-0", className)}
    >
      <defs>
        <linearGradient id="alch-gold" x1="4" y1="4" x2="32" y2="32" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stopColor="#F59E0B" />
          <stop offset="100%" stopColor="#D97706" />
        </linearGradient>
        <linearGradient id="alch-emerald" x1="10" y1="10" x2="26" y2="26" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stopColor="#22C55E" />
          <stop offset="100%" stopColor="#15803D" />
        </linearGradient>
      </defs>
      <rect
        x="1.5"
        y="1.5"
        width="33"
        height="33"
        rx="9"
        fill="var(--surface-alt)"
        stroke="var(--border)"
        strokeWidth="1.5"
      />
      <path
        d="M18 5.5L30.5 18L18 30.5L5.5 18L18 5.5Z"
        stroke="url(#alch-gold)"
        strokeWidth="2"
        strokeLinejoin="round"
      />
      <path
        d="M18 10.5L25.5 18L18 25.5L10.5 18L18 10.5Z"
        fill="url(#alch-emerald)"
        fillOpacity="0.92"
      />
      <circle cx="18" cy="18" r="2.2" fill="var(--surface)" />
    </svg>
  );
}

type ButtonVariant = "primary" | "secondary" | "ghost" | "buy" | "sell" | "danger" | "alchemy";
type ButtonSize = "sm" | "md" | "icon";

interface ButtonProps extends React.ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: ButtonVariant;
  size?: ButtonSize;
}

const BUTTON_VARIANTS: Record<ButtonVariant, string> = {
  primary:
    "bg-[#16A34A] text-white font-semibold hover:bg-[#15803D] border border-[#16A34A] shadow-xs",
  secondary:
    "bg-[var(--btn-sec-bg)] text-[var(--btn-sec-fg)] hover:bg-[var(--btn-sec-hover)] border border-[var(--border)]",
  ghost:
    "bg-transparent text-[var(--fg-muted)] hover:text-[var(--fg)] hover:bg-[var(--surface-hover)] border border-transparent",
  buy:
    "bg-[#16A34A] text-white font-semibold hover:bg-[#15803D] border border-[#16A34A]",
  sell:
    "bg-[#DC2626] text-white font-semibold hover:bg-[#B91C1C] border border-[#DC2626]",
  danger:
    "bg-[var(--danger-soft)] text-[var(--danger-fg)] hover:opacity-90 border border-[var(--danger-border)]",
  alchemy:
    "bg-[var(--alchemy-soft)] text-[var(--alchemy-fg)] hover:opacity-90 border border-[var(--alchemy-border)] font-medium",
};

const BUTTON_SIZES: Record<ButtonSize, string> = {
  sm: "h-8 px-2.5 text-xs rounded-md gap-1.5",
  md: "h-9 px-3.5 text-xs rounded-lg gap-2",
  icon: "h-8 w-8 p-0 rounded-md",
};

export function Button({
  variant = "secondary",
  size = "md",
  className,
  type = "button",
  ...props
}: ButtonProps) {
  return (
    <button
      type={type}
      className={cn(
        "inline-flex items-center justify-center whitespace-nowrap cursor-pointer transition-colors duration-150",
        "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--ring-color)] focus-visible:ring-offset-1 focus-visible:ring-offset-[var(--bg)]",
        "disabled:opacity-45 disabled:pointer-events-none",
        BUTTON_VARIANTS[variant],
        BUTTON_SIZES[size],
        className
      )}
      {...props}
    />
  );
}

type BadgeVariant = "success" | "danger" | "warning" | "neutral" | "alchemy";

const BADGE_VARIANTS: Record<BadgeVariant, string> = {
  success: "bg-[var(--accent-soft)] text-[var(--accent-fg)] border-[var(--accent-border)]",
  danger: "bg-[var(--danger-soft)] text-[var(--danger-fg)] border-[var(--danger-border)]",
  warning: "bg-[var(--alchemy-soft)] text-[var(--alchemy-fg)] border-[var(--alchemy-border)]",
  neutral: "bg-[var(--surface-alt)] text-[var(--fg-muted)] border-[var(--border)]",
  alchemy: "bg-[var(--alchemy-soft)] text-[var(--alchemy-fg)] border-[var(--alchemy-border)]",
};

export function Badge({
  variant = "neutral",
  className,
  ...props
}: React.HTMLAttributes<HTMLSpanElement> & { variant?: BadgeVariant }) {
  return (
    <span
      className={cn(
        "inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] font-medium whitespace-nowrap",
        BADGE_VARIANTS[variant],
        className
      )}
      {...props}
    />
  );
}

export function Input({ className, ...props }: React.InputHTMLAttributes<HTMLInputElement>) {
  return (
    <input
      className={cn(
        "h-8 w-full rounded-lg border border-[var(--border)] bg-[var(--input-bg)] px-2.5 text-xs text-[var(--fg)]",
        "placeholder:text-[var(--fg-subtle)] transition-colors duration-150",
        "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[#16A34A]/60 focus-visible:border-[#16A34A]",
        "disabled:opacity-60",
        className
      )}
      {...props}
    />
  );
}

export function Select({ className, ...props }: React.SelectHTMLAttributes<HTMLSelectElement>) {
  return (
    <select
      className={cn(
        "h-8 w-full rounded-lg border border-[var(--border)] bg-[var(--input-bg)] px-2.5 text-xs text-[var(--fg)] cursor-pointer",
        "transition-colors duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[#16A34A]/60 focus-visible:border-[#16A34A]",
        className
      )}
      {...props}
    />
  );
}

export function Switch({
  checked,
  onChange,
  ariaLabel,
}: {
  checked: boolean;
  onChange: (next: boolean) => void;
  ariaLabel: string;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={ariaLabel}
      onClick={() => onChange(!checked)}
      className={cn(
        "relative inline-flex h-5 w-9 shrink-0 cursor-pointer items-center rounded-full border transition-colors duration-150",
        "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--ring-color)]",
        checked
          ? "bg-[#16A34A] border-[#16A34A]"
          : "bg-[var(--btn-sec-bg)] border-[var(--border)]"
      )}
    >
      <span
        className={cn(
          "pointer-events-none block h-3.5 w-3.5 rounded-full bg-white shadow transition-transform duration-150",
          checked ? "-translate-x-4" : "-translate-x-0.5"
        )}
      />
    </button>
  );
}

export function Modal({
  open,
  title,
  onClose,
  maxWidth = "max-w-md",
  children,
}: {
  open: boolean;
  title: string;
  onClose: () => void;
  maxWidth?: string;
  children: React.ReactNode;
}) {
  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, onClose]);

  if (!open) return null;

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/55 backdrop-blur-xs p-4"
      role="dialog"
      aria-modal="true"
      aria-label={title}
      onClick={onClose}
    >
      <div
        className={cn(
          "w-full rounded-xl border border-[var(--border)] bg-[var(--surface)] p-5 shadow-2xl text-[var(--fg)]",
          maxWidth
        )}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="mb-3 flex items-center justify-between border-b border-[var(--border-soft)] pb-2.5">
          <h3 className="text-sm font-semibold text-[var(--fg)]">{title}</h3>
          <Button variant="ghost" size="sm" onClick={onClose} aria-label="بستن پنجره">
            بستن
          </Button>
        </div>
        {children}
      </div>
    </div>
  );
}
