import React, { useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  Activity,
  ArrowDown,
  ArrowDownToLine,
  ArrowUp,
  Calculator,
  Check,
  CheckCircle2,
  ChevronLeft,
  ChevronRight,
  Clock,
  Copy,
  Download,
  Edit3,
  Eraser,
  Eye,
  EyeOff,
  FlaskConical,
  Gauge,
  Globe,
  ListOrdered,
  Lock,
  LogIn,
  LogOut,
  Minus,
  Moon,
  Plus,
  RefreshCw,
  Save,
  Search,
  Send,
  Server,
  Square,
  Sun,
  Trash2,
  Unlock,
  Upload,
  Users,
  X,
} from "lucide-react";
import {
  AlchimistLogo,
  Badge,
  Button,
  Input,
  Modal,
  Select,
  Switch,
  cn,
} from "./components/ui/primitives";

type OrderSide = "buy" | "sell";
type OrderValidity = "day" | "good_till_cancel" | "fill_and_kill";
type StaggerScope = "platforms" | "accounts";
type VolumeStepMode = "disabled" | "increment" | "decrement";
type StopAfterUnit = "orders" | "seconds";
type StopOnAcceptMode = "none" | "per_account" | "all_accounts";
type LogFilter = "all" | "success" | "failed";
type ThemeMode = "light" | "dark";
type ActiveOrderStatus = "open" | "partially_filled" | "filled" | "cancelled" | "rejected";

interface BrokerMetadata {
  kind: string;
  id: string;
  display_name_fa: string;
  platform_group: string;
  default_base_url: string;
}

interface Account {
  id: string;
  title: string;
  category: string;
  broker: string;
  username: string;
  password: string;
  bourse_code?: string | null;
  buying_power: number;
  is_logged_in: boolean;
  enabled: boolean;
}

interface SymbolInfo {
  isin: string;
  symbol: string;
  company_name: string;
  last_price: number;
  close_price: number;
  min_allowed_price: number;
  max_allowed_price: number;
  state: string;
}

interface MarketDataStatus {
  source: string;
  total_symbols: number;
  is_live: boolean;
  updated_at: string;
  error?: string | null;
}

interface CommissionBreakdown {
  gross_value: number;
  total_commission: number;
  total_tax: number;
  net_value: number;
  effective_rate: number;
}

interface OrderRequest {
  symbol_isin: string;
  symbol_name: string;
  side: OrderSide;
  price: number;
  quantity: number;
  validity: OrderValidity;
  use_buying_power: boolean;
}

interface ActiveOrder {
  order_id: string;
  account_id: string;
  account_title: string;
  broker: string;
  symbol_isin: string;
  symbol_name: string;
  side: OrderSide;
  price: number;
  quantity: number;
  filled_quantity: number;
  order_book_row?: number | null;
  queue_position?: number | null;
  queue_total?: number | null;
  status: ActiveOrderStatus;
  dry_run: boolean;
  updated_at: string;
}

interface ScheduleConfig {
  start_time: string;
  end_time: string;
  smart_start_on_state: boolean;
  burst_enabled: boolean;
  interval_ms: number;
  stagger_scope: StaggerScope;
  stagger_between_accounts_ms: number;
  volume_step_mode: VolumeStepMode;
  volume_reset_after: number;
  stop_after_count: number;
  stop_after_unit: StopAfterUnit;
  stop_on_broker_accept: StopOnAcceptMode;
  warmup_enabled: boolean;
  warmup_before_ms: number;
  burst_count: number;
  auto_start_on_allowed: boolean;
  dry_run: boolean;
}

interface ProfileConfig {
  id: string;
  name: string;
  schedule: ScheduleConfig;
  default_order?: OrderRequest | null;
}

interface OrderResult {
  id: string;
  account_id: string;
  account_title: string;
  broker: string;
  symbol_isin: string;
  side: OrderSide;
  price: number;
  quantity: number;
  success: boolean;
  broker_order_id?: string | null;
  message: string;
  latency_ms: number;
  dry_run: boolean;
  timestamp: string;
}

type BrokerProtocol =
  | "tadbir_online_plus"
  | "exir_rayan"
  | "mofid_easy_trader"
  | "agah_asa"
  | "generic_rest";

interface BrokerEndpointConfig {
  broker: string;
  protocol?: BrokerProtocol;
  base_url: string;
  order_path: string;
  login_path: string;
  orders_path?: string;
  edit_order_path?: string;
  cancel_order_path?: string;
  remain_path?: string;
  custom_auth_header?: string | null;
  cookie_header?: string | null;
  dry_run: boolean;
  timeout_ms: number;
}

interface LoginAttemptResult {
  account_id: string;
  account_title: string;
  success: boolean;
  requires_captcha: boolean;
  captcha_image_base64?: string | null;
  buying_power: number;
  message: string;
}

interface NtpSyncResult {
  server: string;
  offset_ms: number;
  rtt_ms: number;
  synced: boolean;
  detail: string;
}

interface LatencyResult {
  broker: string;
  url: string;
  rtt_ms?: number | null;
  reachable: boolean;
  detail: string;
}

function shiftTimeMs(timeStr: string, deltaMs: number): string {
  const parts = timeStr.replace(/\./g, ":").split(":").map(Number);
  const h = parts[0] || 0;
  const m = parts[1] || 0;
  const s = parts[2] || 0;
  const ms = parts[3] || 0;
  let total = ((h * 3600 + m * 60 + s) * 1000 + ms + deltaMs) % 86_400_000;
  if (total < 0) total += 86_400_000;
  const nh = Math.floor(total / 3_600_000);
  const nm = Math.floor((total % 3_600_000) / 60_000);
  const ns = Math.floor((total % 60_000) / 1000);
  const nms = total % 1000;
  const p = (n: number, l = 2) => String(n).padStart(l, "0");
  return `${p(nh)}:${p(nm)}:${p(ns)}.${p(nms, 3)}`;
}

/** Isolated millisecond clock component so 45ms updates never re-render the parent App. */
const LiveClock = React.memo(function LiveClock({ offsetMs }: { offsetMs: number }) {
  const [clock, setClock] = useState("--:--:--.---");

  useEffect(() => {
    const tick = () => {
      const d = new Date(Date.now() + offsetMs);
      const p = (n: number, l = 2) => String(n).padStart(l, "0");
      setClock(
        `${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}.${p(d.getMilliseconds(), 3)}`
      );
    };
    tick();
    const id = setInterval(tick, 45);
    return () => clearInterval(id);
  }, [offsetMs]);

  return (
    <span dir="ltr" className="font-mono font-bold text-[var(--accent-fg)] tabular-nums clock-glow">
      {clock}
    </span>
  );
});

const NTP_PRESETS = [
  "ir.pool.ntp.org",
  "time.ir",
  "pool.ntp.org",
  "time.google.com",
  "time.cloudflare.com",
];

export default function App() {
  const [theme, setTheme] = useState<ThemeMode>(() => {
    try {
      return localStorage.getItem("alchimist-theme") === "dark" ? "dark" : "light";
    } catch {
      return "light";
    }
  });

  useEffect(() => {
    document.documentElement.classList.toggle("dark", theme === "dark");
    try {
      localStorage.setItem("alchimist-theme", theme);
    } catch {
      // ignore
    }
  }, [theme]);

  // Core lists
  const [brokers, setBrokers] = useState<BrokerMetadata[]>([]);
  const [accounts, setAccounts] = useState<Account[]>([]);
  const [activeAccountIdx, setActiveAccountIdx] = useState(0);
  const [profiles, setProfiles] = useState<ProfileConfig[]>([]);
  const [activeProfileId, setActiveProfileId] = useState("profile-1");
  const [brokerConfigs, setBrokerConfigs] = useState<BrokerEndpointConfig[]>([]);
  const [orderLogs, setOrderLogs] = useState<OrderResult[]>([]);
  const [activeOrders, setActiveOrders] = useState<ActiveOrder[]>([]);
  const [symbols, setSymbols] = useState<SymbolInfo[]>([]);

  // Active Account bar fields
  const [barBroker, setBarBroker] = useState("mofid_easytrader");
  const [barUsername, setBarUsername] = useState("");
  const [barPassword, setBarPassword] = useState("");
  const [showPassword, setShowPassword] = useState(false);

  // Order Info panel (Right panel)
  const [side, setSide] = useState<OrderSide>("buy");
  const [symbolQuery, setSymbolQuery] = useState("فولاد");
  const [symbolIsin, setSymbolIsin] = useState("IRO1FOLD0001");
  const [symbolName, setSymbolName] = useState("فولاد");
  const [selectedSymbol, setSelectedSymbol] = useState<SymbolInfo | null>(null);
  const [symbolDropdownOpen, setSymbolDropdownOpen] = useState(false);
  const [quantity, setQuantity] = useState(1000);
  const [price, setPrice] = useState(4410);
  const [priceLocked, setPriceLocked] = useState(false);
  const [validity, setValidity] = useState<OrderValidity>("day");
  const [commission, setCommission] = useState<CommissionBreakdown | null>(null);

  // Per-account assigned orders map
  const [assignedOrders, setAssignedOrders] = useState<Record<string, OrderRequest>>({});

  // Scheduler panel (Left panel)
  const [smartStart, setSmartStart] = useState(false);
  const [startTime, setStartTime] = useState("08:44:58.000");
  const [endTime, setEndTime] = useState("08:45:10.000");
  const [burstEnabled, setBurstEnabled] = useState(true);
  const [intervalValue, setIntervalValue] = useState(100);
  const [intervalUnit, setIntervalUnit] = useState<"ms" | "s">("ms");
  const [staggerScope, setStaggerScope] = useState<StaggerScope>("platforms");
  const [staggerMs, setStaggerMs] = useState(0);
  const [volumeStepMode, setVolumeStepMode] = useState<VolumeStepMode>("disabled");
  const [volumeResetAfter, setVolumeResetAfter] = useState(50);
  const [stopAfterCount, setStopAfterCount] = useState(2000);
  const [stopAfterUnit, setStopAfterUnit] = useState<StopAfterUnit>("orders");
  const [stopOnAccept, setStopOnAccept] = useState<StopOnAcceptMode>("none");
  const [warmupEnabled, setWarmupEnabled] = useState(false);
  const [warmupBeforeMs, setWarmupBeforeMs] = useState(3500);
  const [dryRun, setDryRun] = useState(true);

  // Runtime state & NTP
  const [runningSchedule, setRunningSchedule] = useState(false);
  const [appStatusText, setAppStatusText] = useState("آماده");
  const [ntpServer, setNtpServer] = useState("pool.ntp.org");
  const [ntpInput, setNtpInput] = useState("pool.ntp.org");
  const [ntpModalOpen, setNtpModalOpen] = useState(false);
  const [ntpOffsetMs, setNtpOffsetMs] = useState(0);
  const [ntpSynced, setNtpSynced] = useState(false);
  const [logFilter, setLogFilter] = useState<LogFilter>("all");
  const [autoScroll, setAutoScroll] = useState(true);
  const [toast, setToast] = useState<string | null>(null);
  const logContainerRef = useRef<HTMLDivElement | null>(null);
  const pendingLogsRef = useRef<OrderResult[]>([]);

  // Modals & Active-order inline edit state
  const [accountsModalOpen, setAccountsModalOpen] = useState(false);
  const [accountsModalTab, setAccountsModalTab] = useState<"accounts" | "orders">("accounts");
  const [ordersAccountFilter, setOrdersAccountFilter] = useState<string>("all");
  const [editingOrderId, setEditingOrderId] = useState<string | null>(null);
  const [editOrderPrice, setEditOrderPrice] = useState<number>(0);
  const [editOrderQty, setEditOrderQty] = useState<number>(0);

  const [brokersModalOpen, setBrokersModalOpen] = useState(false);
  const [brokerSearch, setBrokerSearch] = useState("");
  const [pingingAll, setPingingAll] = useState(false);
  const [latencies, setLatencies] = useState<Record<string, LatencyResult>>({});
  const [backupText, setBackupText] = useState<string | null>(null);
  const [captchaModal, setCaptchaModal] = useState<{
    accountId: string;
    accountTitle: string;
    imageBase64?: string | null;
    detail: string;
  } | null>(null);
  const [captchaInput, setCaptchaInput] = useState("");

  // Add account quick modal inputs
  const [newAccTitle, setNewAccTitle] = useState("");
  const [newAccCat, setNewAccCat] = useState("پیش‌فرض");
  const [newAccBp, setNewAccBp] = useState(100_000_000);
  const [marketStatus, setMarketStatus] = useState<MarketDataStatus | null>(null);
  const [refreshingMarket, setRefreshingMarket] = useState(false);
  const [browserLoginTarget, setBrowserLoginTarget] = useState<{
    broker: string;
    accountId: string | null;
    title: string;
  } | null>(null);

  const notify = (msg: string) => {
    setToast(msg);
    setTimeout(() => setToast(null), 3200);
  };

  const activeAccount: Account | null = accounts[activeAccountIdx] ?? null;

  const brokerMap = useMemo(() => {
    const map: Record<string, BrokerMetadata> = {};
    for (const b of brokers) map[b.kind] = b;
    return map;
  }, [brokers]);

  const filteredLogs = useMemo(() => {
    if (logFilter === "success") return orderLogs.filter((l) => l.success);
    if (logFilter === "failed") return orderLogs.filter((l) => !l.success);
    return orderLogs;
  }, [orderLogs, logFilter]);

  const filteredActiveOrders = useMemo(() => {
    if (ordersAccountFilter === "all") return activeOrders;
    return activeOrders.filter((o) => o.account_id === ordersAccountFilter);
  }, [activeOrders, ordersAccountFilter]);

  const openOrdersCount = useMemo(
    () => activeOrders.filter((o) => o.status === "open" || o.status === "partially_filled").length,
    [activeOrders]
  );

  const filteredBrokerConfigs = useMemo(() => {
    const q = brokerSearch.trim();
    if (!q) return brokerConfigs;
    return brokerConfigs.filter(
      (c) =>
        (brokerMap[c.broker]?.display_name_fa ?? c.broker).includes(q) ||
        c.base_url.includes(q)
    );
  }, [brokerConfigs, brokerSearch, brokerMap]);

  const syncBarFromAccount = (acc: Account | null) => {
    if (!acc) return;
    setBarBroker(acc.broker);
    setBarUsername(acc.username);
    setBarPassword(acc.password);
  };

  const refreshActiveOrders = async () => {
    try {
      const orders = await invoke<ActiveOrder[]>("list_active_orders", { accountId: null });
      setActiveOrders(orders);
    } catch {
      // ignore
    }
  };

  const loadAll = async () => {
    try {
      const [b, a, cfgs, logs, syms, mStatus, profs, savedNtp, actOrders] = await Promise.all([
        invoke<BrokerMetadata[]>("list_brokers"),
        invoke<Account[]>("list_accounts"),
        invoke<BrokerEndpointConfig[]>("get_broker_configs"),
        invoke<OrderResult[]>("list_order_logs", { limit: 150 }),
        invoke<SymbolInfo[]>("search_symbols", { query: "" }),
        invoke<MarketDataStatus>("get_market_status"),
        invoke<ProfileConfig[]>("list_profiles"),
        invoke<string>("get_ntp_server"),
        invoke<ActiveOrder[]>("list_active_orders", { accountId: null }),
      ]);
      setBrokers(b);
      setAccounts(a);
      if (a.length > 0) {
        const idx = Math.min(activeAccountIdx, a.length - 1);
        setActiveAccountIdx(idx);
        syncBarFromAccount(a[idx]);
      }
      setBrokerConfigs(cfgs);
      setOrderLogs(logs);
      setActiveOrders(actOrders);
      setSymbols(syms);
      setMarketStatus(mStatus);
      if (syms.length > 0 && !selectedSymbol) {
        setSelectedSymbol(syms[0]);
        setSymbolIsin(syms[0].isin);
        setSymbolName(syms[0].symbol);
        setSymbolQuery(syms[0].symbol);
        setPrice(syms[0].max_allowed_price || syms[0].last_price);
      }
      setProfiles(profs);
      if (profs.length > 0) setActiveProfileId(profs[0].id);
      setNtpServer(savedNtp);
      setNtpInput(savedNtp);
    } catch (e) {
      notify(`خطا در بارگذاری اولیه: ${String(e)}`);
    }
  };

  useEffect(() => {
    loadAll();

    // Flush buffered order logs every 80ms to keep UI silky smooth during multi-account bursts
    const flushTimer = setInterval(() => {
      if (pendingLogsRef.current.length > 0) {
        const batch = pendingLogsRef.current.splice(0, pendingLogsRef.current.length);
        setOrderLogs((prev) => [...batch.reverse(), ...prev].slice(0, 200));
      }
    }, 80);

    const unlistenPromise = listen<{
      type: string;
      result?: OrderResult;
      total_sent?: number;
      cancelled?: boolean;
    }>("schedule-event", (ev) => {
      if (ev.payload.type === "started") {
        setAppStatusText("در صف انتظار زمان شروع...");
      } else if (ev.payload.type === "warmup_sent") {
        setAppStatusText("سفارش گرم‌کردن ارسال شد");
      } else if (ev.payload.type === "order_completed" && ev.payload.result) {
        setAppStatusText("در حال ارسال سفارش‌ها...");
        pendingLogsRef.current.push(ev.payload.result);
      } else if (ev.payload.type === "finished") {
        setRunningSchedule(false);
        setAppStatusText(ev.payload.cancelled ? "متوقف شد" : "تکمیل شد");
        refreshActiveOrders();
        notify(`عملیات پایان یافت (${ev.payload.total_sent ?? 0} سفارش)`);
      }
    });

    return () => {
      clearInterval(flushTimer);
      unlistenPromise.then((fn) => fn());
    };
  }, []);

  useEffect(() => {
    invoke<CommissionBreakdown>("calculate_commission", {
      isin: symbolIsin,
      side,
      price: Number(price) || 0,
      quantity: Number(quantity) || 0,
    })
      .then(setCommission)
      .catch(() => {});
  }, [symbolIsin, side, price, quantity]);

  useEffect(() => {
    if (autoScroll && logContainerRef.current) {
      logContainerRef.current.scrollTop = 0;
    }
  }, [orderLogs, autoScroll]);

  const currentOrder = (): OrderRequest => ({
    symbol_isin: symbolIsin,
    symbol_name: symbolName,
    side,
    price: Number(price) || 0,
    quantity: Number(quantity) || 0,
    validity,
    use_buying_power: false,
  });

  const currentScheduleConfig = (): ScheduleConfig => ({
    start_time: startTime,
    end_time: endTime,
    smart_start_on_state: smartStart,
    burst_enabled: burstEnabled,
    interval_ms: intervalUnit === "s" ? intervalValue * 1000 : intervalValue,
    stagger_scope: staggerScope,
    stagger_between_accounts_ms: Number(staggerMs) || 0,
    volume_step_mode: volumeStepMode,
    volume_reset_after: Number(volumeResetAfter) || 50,
    stop_after_count: Number(stopAfterCount) || 1,
    stop_after_unit: stopAfterUnit,
    stop_on_broker_accept: stopOnAccept,
    warmup_enabled: warmupEnabled,
    warmup_before_ms: Number(warmupBeforeMs) || 3500,
    burst_count: 1,
    auto_start_on_allowed: smartStart,
    dry_run: dryRun,
  });

  const handleSaveBarAccount = async () => {
    if (!barUsername.trim()) {
      notify("نام کاربری را وارد کنید");
      return;
    }
    const existing = activeAccount;
    const saved = await invoke<Account>("upsert_account", {
      input: {
        id: existing && existing.username === barUsername.trim() ? existing.id : undefined,
        title:
          existing && existing.username === barUsername.trim()
            ? existing.title
            : `${brokerMap[barBroker]?.platform_group ?? "حساب"} - ${barUsername.trim()}`,
        category: existing?.category ?? "پیش‌فرض",
        broker: barBroker,
        username: barUsername.trim(),
        password: barPassword,
        buying_power: existing?.buying_power || 100_000_000,
        enabled: true,
      },
    });
    const refreshed = await invoke<Account[]>("list_accounts");
    setAccounts(refreshed);
    const nextIdx = refreshed.findIndex((x) => x.id === saved.id);
    if (nextIdx >= 0) {
      setActiveAccountIdx(nextIdx);
      syncBarFromAccount(refreshed[nextIdx]);
    }
    notify("حساب با رمزنگاری AES-256-GCM ذخیره شد");
  };

  const handleDeleteActiveAccount = async () => {
    if (!activeAccount) return;
    await invoke("delete_account", { accountId: activeAccount.id });
    setAssignedOrders((prev) => {
      const next = { ...prev };
      delete next[activeAccount.id];
      return next;
    });
    const refreshed = await invoke<Account[]>("list_accounts");
    setAccounts(refreshed);
    const idx = Math.max(0, Math.min(activeAccountIdx, refreshed.length - 1));
    setActiveAccountIdx(idx);
    syncBarFromAccount(refreshed[idx] ?? null);
    notify("حساب حذف شد");
  };

  const handleSwitchAccount = (delta: number) => {
    if (accounts.length === 0) return;
    const nextIdx = (activeAccountIdx + delta + accounts.length) % accounts.length;
    setActiveAccountIdx(nextIdx);
    syncBarFromAccount(accounts[nextIdx]);
  };

  const handleLoginAccounts = async (
    ids: string[],
    manualCaptchas?: Record<string, string>
  ) => {
    let targetIds = ids;
    if (targetIds.length === 0) {
      if (!barUsername.trim() || !barPassword.trim()) {
        notify("لطفاً هم نام کاربری و هم کلمه عبور را وارد کنید");
        return;
      }
      await handleSaveBarAccount();
      const refreshed = await invoke<Account[]>("list_accounts");
      if (refreshed.length === 0) return;
      targetIds = [refreshed[refreshed.length - 1].id];
    }

    const res = await invoke<LoginAttemptResult[]>("batch_login", {
      accountIds: targetIds,
      manualCaptchas: manualCaptchas ?? null,
    });
    const needCaptcha = res.find((r) => r.requires_captcha);
    if (needCaptcha) {
      setCaptchaInput("");
      setCaptchaModal({
        accountId: needCaptcha.account_id,
        accountTitle: needCaptcha.account_title,
        imageBase64: needCaptcha.captcha_image_base64,
        detail: needCaptcha.message,
      });
    }
    const okCount = res.filter((r) => r.success).length;
    const firstFail = res.find((r) => !r.success);
    const refreshed = await invoke<Account[]>("list_accounts");
    setAccounts(refreshed);
    if (okCount === 0 && firstFail) {
      notify(`خطا در ورود: ${firstFail.message}`);
    } else {
      notify(`ورود: ${okCount} از ${res.length} حساب متصل شد`);
    }
  };

  const handleLogoutActive = async () => {
    if (!activeAccount) return;
    await invoke("logout_account", { accountId: activeAccount.id });
    const refreshed = await invoke<Account[]>("list_accounts");
    setAccounts(refreshed);
    notify(`نشست ${activeAccount.title} بسته شد`);
  };

  const handleOpenBrowserLogin = async (targetAccount?: Account | null) => {
    const broker = targetAccount?.broker ?? barBroker;
    const accountId =
      targetAccount?.id ?? (activeAccount?.broker === barBroker ? activeAccount.id : null);
    const title = brokerMap[broker]?.display_name_fa ?? broker;
    try {
      await invoke("open_broker_login_window", { broker, accountId });
      setBrowserLoginTarget({ broker, accountId, title });
      notify(`مرورگر ورود ${title} باز شد`);
    } catch (e) {
      notify(`خطا در باز کردن مرورگر: ${String(e)}`);
    }
  };

  const handleCaptureBrowserSession = async () => {
    if (!browserLoginTarget) return;
    try {
      const res = await invoke<LoginAttemptResult>("capture_broker_session", {
        broker: browserLoginTarget.broker,
        accountId: browserLoginTarget.accountId,
        username: barUsername.trim() || null,
      });
      setBrowserLoginTarget(null);
      setDryRun(false);
      await loadAll();
      notify(`${res.message} — حالت ارسال واقعی (Live) فعال شد`);
    } catch (e) {
      notify(String(e));
    }
  };

  const handleToggleGlobalDryRun = async () => {
    const next = !dryRun;
    setDryRun(next);
    try {
      await invoke("set_global_dry_run", { dryRun: next });
      const cfgs = await invoke<BrokerEndpointConfig[]>("get_broker_configs");
      setBrokerConfigs(cfgs);
      notify(
        next
          ? "حالت شبیه‌ساز (Dry-Run) برای همه کارگزاری‌ها فعال شد"
          : "حالت ارسال واقعی (Live) برای همه کارگزاری‌ها فعال شد"
      );
    } catch (e) {
      notify(String(e));
    }
  };

  const handleRefreshMarketData = async () => {
    setRefreshingMarket(true);
    try {
      const [syms, st] = await invoke<[SymbolInfo[], MarketDataStatus]>("refresh_market_data");
      setSymbols(syms);
      setMarketStatus(st);
      if (st.is_live) {
        notify(`${st.total_symbols.toLocaleString("fa-IR")} نماد و قیمت آنلاین دریافت شد`);
      } else {
        notify(st.error || "عدم دسترسی به TSETMC (در صورت روشن بودن VPN آن را خاموش کنید)");
      }
    } catch (e) {
      notify(String(e));
    } finally {
      setRefreshingMarket(false);
    }
  };

  const handleApplyProfile = (profileId: string) => {
    setActiveProfileId(profileId);
    const prof = profiles.find((p) => p.id === profileId);
    if (!prof) return;
    const s = prof.schedule;
    setSmartStart(s.smart_start_on_state);
    setStartTime(s.start_time);
    setEndTime(s.end_time);
    setBurstEnabled(s.burst_enabled);
    if (s.interval_ms >= 1000 && s.interval_ms % 1000 === 0) {
      setIntervalUnit("s");
      setIntervalValue(s.interval_ms / 1000);
    } else {
      setIntervalUnit("ms");
      setIntervalValue(s.interval_ms);
    }
    setStaggerScope(s.stagger_scope);
    setStaggerMs(s.stagger_between_accounts_ms);
    setVolumeStepMode(s.volume_step_mode);
    setVolumeResetAfter(s.volume_reset_after);
    setStopAfterCount(s.stop_after_count);
    setStopAfterUnit(s.stop_after_unit);
    setStopOnAccept(s.stop_on_broker_accept);
    setWarmupEnabled(s.warmup_enabled);
    setWarmupBeforeMs(s.warmup_before_ms);
    setDryRun(s.dry_run);
    notify(`پروفایل «${prof.name}» بارگذاری شد`);
  };

  const handleSaveProfile = async () => {
    const existing = profiles.find((p) => p.id === activeProfileId);
    const prof: ProfileConfig = {
      id: existing?.id ?? `profile-${Date.now()}`,
      name: existing?.name ?? `پروفایل ${profiles.length + 1}`,
      schedule: currentScheduleConfig(),
      default_order: currentOrder(),
    };
    await invoke("upsert_profile", { profile: prof });
    const list = await invoke<ProfileConfig[]>("list_profiles");
    setProfiles(list);
    notify(`تنظیمات در «${prof.name}» ذخیره شد`);
  };

  const handleNewProfile = async () => {
    const num = profiles.length + 1;
    const prof: ProfileConfig = {
      id: `profile-${Date.now()}`,
      name: `پروفایل ${num}`,
      schedule: currentScheduleConfig(),
      default_order: currentOrder(),
    };
    await invoke("upsert_profile", { profile: prof });
    const list = await invoke<ProfileConfig[]>("list_profiles");
    setProfiles(list);
    setActiveProfileId(prof.id);
    notify(`«${prof.name}» ساخته شد`);
  };

  const handleSearchSymbols = async (q: string) => {
    setSymbolQuery(q);
    setSymbolDropdownOpen(true);
    const list = await invoke<SymbolInfo[]>("search_symbols", { query: q });
    setSymbols(list);
  };

  const handleCalcMaxQty = async () => {
    const bp = activeAccount?.buying_power || 100_000_000;
    const maxQty = await invoke<number>("max_affordable_quantity", {
      isin: symbolIsin,
      buyingPower: bp,
      price: Number(price) || 1,
    });
    setQuantity(maxQty);
    notify(`حداکثر حجم قابل خرید با قدرت خرید فعال: ${maxQty.toLocaleString("fa-IR")} سهم`);
  };

  const handleAssignCurrentAccount = () => {
    if (!activeAccount) {
      notify("ابتدا یک حساب ثبت یا انتخاب کنید");
      return;
    }
    const ord = currentOrder();
    setAssignedOrders((prev) => ({ ...prev, [activeAccount.id]: ord }));
    notify(`سفارش ${ord.symbol_name} برای «${activeAccount.title}» تنظیم شد`);
  };

  const handleAssignAllAccounts = (byBuyingPower: boolean) => {
    if (accounts.length === 0) {
      notify("هیچ حسابی ثبت نشده است");
      return;
    }
    const base = currentOrder();
    const next: Record<string, OrderRequest> = {};
    for (const acc of accounts) {
      next[acc.id] = { ...base, use_buying_power: byBuyingPower };
    }
    setAssignedOrders(next);
    notify(
      byBuyingPower
        ? `سفارش بر اساس قدرت خرید برای همه ${accounts.length} حساب تنظیم شد`
        : `سفارش مشابه برای همه ${accounts.length} حساب تنظیم شد`
    );
  };

  const assignedCount = Object.keys(assignedOrders).length;

  const handleFireOnce = async () => {
    const targetIds =
      assignedCount > 0
        ? Object.keys(assignedOrders)
        : activeAccount
          ? [activeAccount.id]
          : [];
    if (targetIds.length === 0) {
      notify("ابتدا حداقل یک حساب اضافه یا تنظیم کنید");
      return;
    }
    try {
      const res = await invoke<OrderResult[]>("fire_orders_once", {
        accountIds: targetIds,
        order: currentOrder(),
        accountOrders: assignedOrders,
        dryRun,
        staggerScope,
        staggerMs: Number(staggerMs) || 0,
      });
      await refreshActiveOrders();
      notify(`ارسال یکباره انجام شد (${res.length} سفارش)`);
    } catch (e) {
      notify(String(e));
    }
  };

  const handleToggleSchedule = async () => {
    if (runningSchedule) {
      await invoke("stop_schedule");
      setRunningSchedule(false);
      setAppStatusText("متوقف شد");
      notify("زمان‌بند متوقف شد");
      return;
    }
    const targetIds =
      assignedCount > 0
        ? Object.keys(assignedOrders)
        : accounts.map((a) => a.id);
    if (targetIds.length === 0) {
      notify("ابتدا حداقل یک حساب اضافه کنید");
      return;
    }
    try {
      setRunningSchedule(true);
      setAppStatusText("زمان‌بندی فعال");
      await invoke("start_schedule", {
        accountIds: targetIds,
        order: currentOrder(),
        accountOrders: assignedOrders,
        config: currentScheduleConfig(),
      });
      notify(`زمان‌بند برای ${targetIds.length} حساب فعال شد`);
    } catch (e) {
      setRunningSchedule(false);
      setAppStatusText("خطا");
      notify(String(e));
    }
  };

  const handleSyncNtp = async () => {
    const res = await invoke<NtpSyncResult>("sync_ntp", { server: ntpServer });
    setNtpOffsetMs(res.offset_ms);
    setNtpSynced(res.synced);
    notify(res.detail);
  };

  const handleSaveNtpServer = async (srv: string) => {
    try {
      const clean = srv.trim();
      if (!clean) {
        notify("آدرس سرور NTP نمی‌تواند خالی باشد");
        return;
      }
      const res = await invoke<NtpSyncResult>("set_ntp_server", { server: clean });
      setNtpServer(clean);
      setNtpInput(clean);
      setNtpOffsetMs(res.offset_ms);
      setNtpSynced(res.synced);
      setNtpModalOpen(false);
      notify(`سرور NTP به ${clean} تغییر یافت — ${res.detail}`);
    } catch (e) {
      notify(String(e));
    }
  };

  const handleRefreshQueues = async () => {
    const updated = await invoke<ActiveOrder[]>("refresh_order_queues", {
      accountId: ordersAccountFilter === "all" ? null : ordersAccountFilter,
    });
    if (ordersAccountFilter === "all") {
      setActiveOrders(updated);
    } else {
      await refreshActiveOrders();
    }
    notify("جایگاه و ردیف صف سفارش‌ها بروزرسانی شد");
  };

  const handleSaveOrderEdit = async (orderId: string) => {
    try {
      await invoke<ActiveOrder>("edit_active_order", {
        orderId,
        newPrice: Number(editOrderPrice),
        newQuantity: Number(editOrderQty),
      });
      setEditingOrderId(null);
      await refreshActiveOrders();
      notify("سفارش با موفقیت ویرایش شد");
    } catch (e) {
      notify(String(e));
    }
  };

  const handleCancelOrder = async (orderId: string) => {
    try {
      await invoke<ActiveOrder>("cancel_active_order", { orderId });
      await refreshActiveOrders();
      notify("سفارش لغو شد");
    } catch (e) {
      notify(String(e));
    }
  };

  const handleMeasureLatency = async (broker: string) => {
    const res = await invoke<LatencyResult>("measure_broker_latency", { broker });
    setLatencies((prev) => ({ ...prev, [broker]: res }));
  };

  const handlePingAll = async () => {
    setPingingAll(true);
    try {
      await Promise.all(
        filteredBrokerConfigs.map(async (cfg) => {
          const res = await invoke<LatencyResult>("measure_broker_latency", {
            broker: cfg.broker,
          });
          setLatencies((prev) => ({ ...prev, [cfg.broker]: res }));
        })
      );
      notify("سنجش تأخیر کارگزاری‌ها تکمیل شد");
    } finally {
      setPingingAll(false);
    }
  };

  const handleClearLogs = async () => {
    await invoke("clear_order_logs");
    setOrderLogs([]);
    notify("جدول لاگ پاک شد");
  };

  const handleExportLogs = () => {
    const text = JSON.stringify(orderLogs, null, 2);
    navigator.clipboard?.writeText(text);
    notify("لاگ سفارش‌ها در کلیپ‌بورد کپی شد");
  };

  const setTimeToNow = (setter: (v: string) => void, addMs = 0) => {
    const d = new Date(Date.now() + ntpOffsetMs + addMs);
    const p = (n: number, l = 2) => String(n).padStart(l, "0");
    setter(`${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}.${p(d.getMilliseconds(), 3)}`);
  };

  return (
    <div className="flex h-screen w-full flex-col overflow-hidden bg-[var(--bg)] text-[var(--fg)] transition-colors duration-150">
      {/* ROW 1: Top Account & Auth Toolbar */}
      <header className="shrink-0 border-b border-[var(--border)] bg-[var(--surface)] shadow-xs">
        <div className="flex flex-wrap items-center gap-2 px-3 py-2">
          <div className="flex items-center gap-2 pl-2 border-l border-[var(--border-soft)]">
            <AlchimistLogo className="h-7 w-7" />
            <span className="text-sm font-bold tracking-tight text-[var(--fg)]">Alchimist</span>
          </div>

          <div className="flex items-center gap-1.5">
            <label className="text-[11px] text-[var(--fg-muted)] whitespace-nowrap">کارگزاری:</label>
            <Select
              value={barBroker}
              onChange={(e) => setBarBroker(e.target.value)}
              className="w-44"
              aria-label="انتخاب کارگزاری"
            >
              {brokers.map((b) => (
                <option key={b.kind} value={b.kind}>
                  {b.display_name_fa}
                </option>
              ))}
            </Select>
          </div>

          <div className="flex items-center gap-1.5">
            <label className="text-[11px] text-[var(--fg-muted)] whitespace-nowrap">نام کاربری:</label>
            <Input
              value={barUsername}
              onChange={(e) => setBarUsername(e.target.value)}
              placeholder="کد ملی / نام کاربری"
              className="h-8 w-36"
            />
          </div>

          <div className="flex items-center gap-1.5">
            <label className="text-[11px] text-[var(--fg-muted)] whitespace-nowrap">کلمه عبور:</label>
            <div className="relative w-36">
              <Input
                type={showPassword ? "text" : "password"}
                value={barPassword}
                onChange={(e) => setBarPassword(e.target.value)}
                placeholder="••••••••"
                className="h-8 pl-8"
              />
              <button
                type="button"
                aria-label={showPassword ? "مخفی کردن رمز" : "نمایش رمز"}
                onClick={() => setShowPassword((v) => !v)}
                className="absolute left-2 top-2 text-[var(--fg-muted)] hover:text-[var(--fg)] cursor-pointer"
              >
                {showPassword ? <EyeOff size={14} /> : <Eye size={14} />}
              </button>
            </div>
          </div>

          <div className="flex items-center gap-1">
            <Button
              variant="secondary"
              size="icon"
              onClick={() => handleSwitchAccount(-1)}
              title="حساب قبلی"
              aria-label="حساب قبلی"
            >
              <ChevronRight size={14} />
            </Button>
            <Button
              variant="secondary"
              size="sm"
              onClick={() => {
                setAccountsModalTab("accounts");
                refreshActiveOrders();
                setAccountsModalOpen(true);
              }}
              title="مدیریت حساب‌ها و جایگاه سفارش‌ها"
            >
              <Users size={13} className="text-[var(--accent-fg)]" />
              <span>{accounts.length}</span>
              {openOrdersCount > 0 && (
                <span className="rounded-full bg-[var(--alchemy-soft)] px-1.5 text-[10px] text-[var(--alchemy-fg)]">
                  {openOrdersCount} صف
                </span>
              )}
            </Button>
            <Button
              variant="secondary"
              size="icon"
              onClick={() => handleSwitchAccount(1)}
              title="حساب بعدی"
              aria-label="حساب بعدی"
            >
              <ChevronLeft size={14} />
            </Button>
            <Button
              variant="secondary"
              size="icon"
              onClick={handleSaveBarAccount}
              title="ذخیره حساب"
              aria-label="ذخیره حساب"
            >
              <Save size={14} className="text-[var(--alchemy-fg)]" />
            </Button>
            <Button
              variant="danger"
              size="icon"
              onClick={handleDeleteActiveAccount}
              title="حذف حساب فعال"
              aria-label="حذف حساب فعال"
            >
              <Minus size={14} />
            </Button>
          </div>

          <div className="mr-auto flex items-center gap-1.5">
            <Button
              variant="primary"
              size="sm"
              onClick={() =>
                handleLoginAccounts(
                  activeAccount &&
                    activeAccount.broker === barBroker &&
                    activeAccount.username === barUsername.trim() &&
                    barPassword.trim()
                    ? [activeAccount.id]
                    : []
                )
              }
            >
              <LogIn size={13} />
              ورود
            </Button>
            <Button
              variant="secondary"
              size="sm"
              onClick={() => handleOpenBrowserLogin(null)}
              title="باز کردن سایت رسمی کارگزاری برای ورود واقعی (OTP/کپچا) و دریافت خودکار نشست"
            >
              <Globe size={13} className="text-[var(--accent-fg)]" />
              ورود واقعی (مرورگر)
            </Button>
            <Button variant="alchemy" size="sm" onClick={handleLogoutActive}>
              <LogOut size={13} />
              خروج
            </Button>
          </div>
        </div>

        {browserLoginTarget && (
          <div className="flex flex-wrap items-center justify-between gap-2 border-t border-[var(--accent-border)] bg-[var(--accent-soft)] px-3 py-1.5 text-xs">
            <span className="font-medium text-[var(--accent-fg)]">
              پنجره مرورگر کارگزاری برای «{browserLoginTarget.title}» باز است — پس از تکمیل ورود (و وارد کردن کپچا/کد پیامکی)، دکمه زیر را بزنید:
            </span>
            <div className="flex items-center gap-1.5">
              <Button variant="primary" size="sm" onClick={handleCaptureBrowserSession}>
                <Check size={13} /> دریافت نشست و اتصال واقعی
              </Button>
              <Button
                variant="ghost"
                size="sm"
                onClick={() => setBrowserLoginTarget(null)}
              >
                بستن اعلان
              </Button>
            </div>
          </div>
        )}

        {/* ROW 1b: Status, Profile, Active Orders Shortcut & Theme Toggle Sub-bar */}
        <div className="flex flex-wrap items-center justify-between gap-2 border-t border-[var(--border-soft)] bg-[var(--surface-alt)] px-3 py-1.5 text-xs">
          <div className="flex flex-wrap items-center gap-3">
            <div className="flex items-center gap-1.5">
              <span className="text-[11px] text-[var(--fg-muted)]">وضعیت:</span>
              <Badge
                variant={
                  activeAccount?.is_logged_in
                    ? dryRun
                      ? "warning"
                      : "success"
                    : "neutral"
                }
              >
                {activeAccount
                  ? activeAccount.is_logged_in
                    ? dryRun
                      ? `متصل شبیه‌ساز (${activeAccount.title})`
                      : `متصل واقعی (${activeAccount.title})`
                    : `خارج (${activeAccount.title})`
                  : "بدون حساب فعال"}
              </Badge>
              {activeAccount && (
                <span className="text-[11px] font-medium text-[var(--alchemy-fg)] tabular-nums">
                  قدرت خرید: {activeAccount.buying_power.toLocaleString("fa-IR")} ریال
                </span>
              )}
            </div>

            <div className="flex items-center gap-1.5 border-r border-[var(--border-soft)] pr-3">
              <span className="text-[11px] text-[var(--fg-muted)]">وضعیت برنامه:</span>
              <Badge variant={runningSchedule ? "warning" : "success"}>{appStatusText}</Badge>
            </div>
          </div>

          <div className="flex flex-wrap items-center gap-2">
            <div className="flex items-center gap-1.5">
              <span className="text-[11px] text-[var(--fg-muted)]">پروفایل:</span>
              <Select
                value={activeProfileId}
                onChange={(e) => handleApplyProfile(e.target.value)}
                className="h-7 w-28 text-[11px]"
                aria-label="انتخاب پروفایل"
              >
                {profiles.map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.name}
                  </option>
                ))}
              </Select>
              <Button variant="ghost" size="icon" className="h-7 w-7" onClick={handleSaveProfile} title="ذخیره پروفایل">
                <Save size={13} />
              </Button>
              <Button variant="ghost" size="icon" className="h-7 w-7" onClick={handleNewProfile} title="پروفایل جدید">
                <Plus size={13} />
              </Button>
            </div>

            <Button
              variant="secondary"
              size="sm"
              className="h-7"
              onClick={() => {
                setAccountsModalTab("orders");
                refreshActiveOrders();
                setAccountsModalOpen(true);
              }}
            >
              <ListOrdered size={12} className="text-[var(--accent-fg)]" />
              سفارش‌ها و صف ({openOrdersCount})
            </Button>

            <button
              type="button"
              onClick={handleToggleGlobalDryRun}
              className={cn(
                "inline-flex items-center gap-1 rounded-full border px-2.5 py-0.5 text-[11px] font-medium cursor-pointer transition-colors",
                dryRun
                  ? "border-[var(--alchemy-border)] bg-[var(--alchemy-soft)] text-[var(--alchemy-fg)]"
                  : "border-[var(--danger-border)] bg-[var(--danger-soft)] text-[var(--danger-fg)]"
              )}
            >
              <FlaskConical size={11} />
              {dryRun ? "شبیه‌ساز (Dry-Run)" : "ارسال واقعی (Live)"}
            </button>

            <Button variant="ghost" size="sm" className="h-7" onClick={() => setBrokersModalOpen(true)}>
              <Server size={12} />
              کارگزاری‌ها (۲۲)
            </Button>
            <Button
              variant="ghost"
              size="sm"
              className="h-7"
              onClick={async () => setBackupText(await invoke<string>("export_backup"))}
            >
              <Download size={12} />
              بکاپ
            </Button>

            <Button
              variant="secondary"
              size="sm"
              className="h-7"
              onClick={() => setTheme((t) => (t === "light" ? "dark" : "light"))}
              aria-label={theme === "light" ? "تغییر به تم تیره" : "تغییر به تم روشن"}
            >
              {theme === "light" ? (
                <>
                  <Moon size={12} className="text-[#475569]" />
                  <span>تم تیره</span>
                </>
              ) : (
                <>
                  <Sun size={12} className="text-[#FCD34D]" />
                  <span>تم روشن</span>
                </>
              )}
            </Button>
          </div>
        </div>
      </header>

      {/* MAIN COCKPIT BODY */}
      <main className="flex flex-1 flex-col gap-2.5 overflow-hidden p-2.5">
        {/* ROW 2: Dual Panels */}
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-2.5 shrink-0">
          {/* RIGHT PANEL: اطلاعات سفارش */}
          <section
            style={{ boxShadow: "var(--shadow-card)" }}
            className={cn(
              "rounded-xl border bg-[var(--surface)] overflow-hidden",
              side === "buy" ? "border-[var(--accent-border)]" : "border-[var(--danger-border)]"
            )}
          >
            <div
              className={cn(
                "flex items-center justify-between px-3.5 py-2 border-b text-xs font-bold",
                side === "buy"
                  ? "bg-[var(--accent-soft)] border-[var(--accent-border)] text-[var(--accent-fg)]"
                  : "bg-[var(--danger-soft)] border-[var(--danger-border)] text-[var(--danger-fg)]"
              )}
            >
              <span>اطلاعات سفارش</span>
              <div className="flex items-center gap-2">
                {marketStatus && (
                  <Badge variant={marketStatus.is_live ? "success" : "warning"}>
                    {marketStatus.is_live
                      ? `${marketStatus.total_symbols.toLocaleString("fa-IR")} نماد آنلاین`
                      : "آفلاین (VPN را خاموش کنید)"}
                  </Badge>
                )}
                <span className="text-[11px] font-normal text-[var(--fg-muted)] tabular-nums">
                  {symbolName} ({symbolIsin})
                </span>
              </div>
            </div>

            <div className="p-3 space-y-2 text-xs">
              <div className="grid grid-cols-12 items-center gap-2">
                <label className="col-span-4 text-[var(--fg-muted)]">نوع سفارش:</label>
                <div className="col-span-8 grid grid-cols-2 gap-1.5">
                  <Button
                    size="sm"
                    variant={side === "buy" ? "buy" : "secondary"}
                    onClick={() => setSide("buy")}
                  >
                    خرید
                  </Button>
                  <Button
                    size="sm"
                    variant={side === "sell" ? "sell" : "secondary"}
                    onClick={() => setSide("sell")}
                  >
                    فروش
                  </Button>
                </div>
              </div>

              <div className="grid grid-cols-12 items-center gap-2">
                <label className="col-span-4 text-[var(--fg-muted)]">نام نماد:</label>
                <div className="col-span-8 relative flex items-center gap-1">
                  <div className="relative flex-1">
                    <Input
                      value={symbolQuery}
                      onFocus={() => setSymbolDropdownOpen(true)}
                      onBlur={() => setTimeout(() => setSymbolDropdownOpen(false), 180)}
                      onChange={(e) => handleSearchSymbols(e.target.value)}
                      placeholder="جستجوی نماد (فولاد، فملی، اهرم...)"
                      className="h-8"
                    />
                    {symbolDropdownOpen && symbols.length > 0 && (
                      <div className="absolute right-0 left-0 top-9 z-30 max-h-60 overflow-y-auto rounded-lg border border-[var(--border)] bg-[var(--surface)] shadow-xl">
                        {symbols.slice(0, 40).map((s) => (
                          <button
                            key={s.isin}
                            type="button"
                            onMouseDown={() => {
                              setSelectedSymbol(s);
                              setSymbolIsin(s.isin);
                              setSymbolName(s.symbol);
                              setSymbolQuery(s.symbol);
                              if (!priceLocked) {
                                setPrice(
                                  side === "buy"
                                    ? s.max_allowed_price || s.last_price
                                    : s.min_allowed_price || s.last_price
                                );
                              }
                              setSymbolDropdownOpen(false);
                            }}
                            className="flex w-full items-center justify-between gap-2 px-3 py-1.5 text-xs hover:bg-[var(--surface-hover)] cursor-pointer text-right"
                          >
                            <div className="min-w-0">
                              <span className="font-semibold text-[var(--fg)]">{s.symbol}</span>{" "}
                              <span className="text-[10px] text-[var(--fg-subtle)] truncate">
                                {s.company_name}
                              </span>
                            </div>
                            <span className="shrink-0 text-[11px] text-[var(--fg-muted)] tabular-nums">
                              آخرین: {s.last_price.toLocaleString("fa-IR")} · سقف:{" "}
                              {s.max_allowed_price.toLocaleString("fa-IR")}
                            </span>
                          </button>
                        ))}
                      </div>
                    )}
                  </div>
                  <Button
                    variant="secondary"
                    size="icon"
                    disabled={refreshingMarket}
                    onClick={handleRefreshMarketData}
                    title="دریافت آنلاین لیست تمام نمادهای بورس و فرابورس"
                    aria-label="بروزرسانی آنلاین نمادها"
                  >
                    <RefreshCw size={13} className={refreshingMarket ? "animate-spin" : ""} />
                  </Button>
                </div>
              </div>

              <div className="grid grid-cols-12 items-center gap-2">
                <label className="col-span-4 text-[var(--fg-muted)]">تعداد سفارش (حجم):</label>
                <div className="col-span-8 flex items-center gap-1">
                  <Input
                    type="number"
                    dir="ltr"
                    className="h-8 flex-1 tabular-nums"
                    value={quantity}
                    onChange={(e) => setQuantity(Math.max(0, Number(e.target.value)))}
                  />
                  <Button
                    variant="secondary"
                    size="icon"
                    onClick={() => setQuantity((q) => q + 100)}
                    title="افزایش حجم"
                    aria-label="افزایش حجم"
                  >
                    <ArrowUp size={13} />
                  </Button>
                  <Button
                    variant="secondary"
                    size="icon"
                    onClick={() => setQuantity((q) => Math.max(1, q - 100))}
                    title="کاهش حجم"
                    aria-label="کاهش حجم"
                  >
                    <ArrowDown size={13} />
                  </Button>
                  <Button
                    variant="alchemy"
                    size="icon"
                    onClick={handleCalcMaxQty}
                    title="محاسبه حداکثر حجم از قدرت خرید"
                    aria-label="محاسبه حجم از قدرت خرید"
                  >
                    <Calculator size={13} />
                  </Button>
                </div>
              </div>

              <div className="grid grid-cols-12 items-center gap-2">
                <label className="col-span-4 text-[var(--fg-muted)]">قیمت (ریال):</label>
                <div className="col-span-8 flex items-center gap-1">
                  <Input
                    type="number"
                    dir="ltr"
                    disabled={priceLocked}
                    className="h-8 flex-1 tabular-nums"
                    value={price}
                    onChange={(e) => setPrice(Math.max(0, Number(e.target.value)))}
                  />
                  <Button
                    variant={priceLocked ? "alchemy" : "secondary"}
                    size="icon"
                    onClick={() => setPriceLocked((v) => !v)}
                    title={priceLocked ? "باز کردن قفل قیمت" : "قفل کردن قیمت"}
                    aria-label="قفل قیمت"
                  >
                    {priceLocked ? <Lock size={13} /> : <Unlock size={13} />}
                  </Button>
                  <Button
                    variant="secondary"
                    size="icon"
                    onClick={() =>
                      selectedSymbol && setPrice(selectedSymbol.max_allowed_price)
                    }
                    title="تنظیم روی سقف مجاز"
                    aria-label="سقف مجاز"
                  >
                    <ArrowUp size={13} className="text-[var(--accent-fg)]" />
                  </Button>
                  <Button
                    variant="secondary"
                    size="icon"
                    onClick={() =>
                      selectedSymbol && setPrice(selectedSymbol.min_allowed_price)
                    }
                    title="تنظیم روی کف مجاز"
                    aria-label="کف مجاز"
                  >
                    <ArrowDown size={13} className="text-[var(--danger-fg)]" />
                  </Button>
                </div>
              </div>

              <div className="grid grid-cols-12 items-center gap-2">
                <label className="col-span-4 text-[var(--fg-muted)]">اعتبار:</label>
                <div className="col-span-8">
                  <Select
                    value={validity}
                    onChange={(e) => setValidity(e.target.value as OrderValidity)}
                    aria-label="اعتبار سفارش"
                  >
                    <option value="day">روز</option>
                    <option value="good_till_cancel">معتبر تا لغو</option>
                    <option value="fill_and_kill">اجرا و حذف</option>
                  </Select>
                </div>
              </div>

              <div className="grid grid-cols-12 items-center gap-2">
                <label className="col-span-4 text-[var(--fg-muted)]">مبلغ سفارش:</label>
                <div
                  dir="ltr"
                  className="col-span-8 h-8 flex items-center justify-end rounded-lg border border-[var(--border-soft)] bg-[var(--surface-alt)] px-3 font-mono tabular-nums text-[var(--fg)]"
                >
                  {(commission?.gross_value ?? 0).toLocaleString("fa-IR")}
                </div>
              </div>

              <div className="grid grid-cols-12 items-center gap-2">
                <label className="col-span-4 text-[var(--fg-muted)]">کارمزد سفارش:</label>
                <div
                  dir="ltr"
                  className="col-span-8 h-8 flex items-center justify-end rounded-lg border border-[var(--border-soft)] bg-[var(--surface-alt)] px-3 font-mono tabular-nums text-[var(--alchemy-fg)]"
                >
                  {((commission?.total_commission ?? 0) + (commission?.total_tax ?? 0)).toLocaleString(
                    "fa-IR"
                  )}
                </div>
              </div>

              <div className="grid grid-cols-12 items-center gap-2">
                <label className="col-span-4 text-[var(--fg-muted)]">مبلغ سفارش با کارمزد:</label>
                <div
                  dir="ltr"
                  className="col-span-8 h-8 flex items-center justify-end rounded-lg border border-[var(--accent-border)] bg-[var(--accent-soft)] px-3 font-mono font-bold tabular-nums text-[var(--accent-fg)]"
                >
                  {(commission?.net_value ?? 0).toLocaleString("fa-IR")}
                </div>
              </div>

              <div className="grid grid-cols-12 items-center gap-2">
                <label className="col-span-4 text-[var(--fg-muted)]">وضعیت نماد:</label>
                <div className="col-span-8 flex items-center justify-between rounded-lg border border-[var(--border-soft)] bg-[var(--surface-alt)] px-3 py-1.5 text-[11px]">
                  <Badge variant="success">مجاز</Badge>
                  {selectedSymbol && (
                    <span className="text-[var(--fg-muted)] tabular-nums">
                      بازه: {selectedSymbol.min_allowed_price.toLocaleString("fa-IR")} تا{" "}
                      {selectedSymbol.max_allowed_price.toLocaleString("fa-IR")}
                    </span>
                  )}
                </div>
              </div>
            </div>
          </section>

          {/* LEFT PANEL: زمان‌بندی ارسال سفارش - همه حساب‌ها */}
          <section
            style={{ boxShadow: "var(--shadow-card)" }}
            className="rounded-xl border border-[var(--border)] bg-[var(--surface)] overflow-hidden"
          >
            <div className="flex items-center justify-between px-3.5 py-2 border-b border-[var(--border-soft)] bg-[var(--surface-alt)] text-xs font-bold text-[var(--fg)]">
              <span>زمان‌بندی ارسال سفارش - همه حساب‌ها</span>
              <Badge variant="alchemy">{assignedCount} حساب تنظیم‌شده</Badge>
            </div>

            <div className="p-3 space-y-2 text-xs">
              <div className="flex items-center justify-between py-0.5">
                <span className="text-[var(--fg)]">شروع هوشمند بعد از تغییر وضعیت نماد:</span>
                <Switch
                  checked={smartStart}
                  onChange={setSmartStart}
                  ariaLabel="شروع هوشمند بعد از تغییر وضعیت نماد"
                />
              </div>

              <div className="grid grid-cols-12 items-center gap-2">
                <label className="col-span-4 text-[var(--fg-muted)]">زمان شروع:</label>
                <div className="col-span-8 flex items-center gap-1">
                  <Input
                    dir="ltr"
                    className="h-8 flex-1 font-mono tabular-nums text-center"
                    value={startTime}
                    onChange={(e) => setStartTime(e.target.value)}
                  />
                  <Button
                    variant="secondary"
                    size="icon"
                    onClick={() => setStartTime((t) => shiftTimeMs(t, -100))}
                    title="کاهش ۱۰۰ میلی‌ثانیه"
                    aria-label="کاهش زمان شروع"
                  >
                    <Minus size={13} />
                  </Button>
                  <Button
                    variant="secondary"
                    size="icon"
                    onClick={() => setTimeToNow(setStartTime, 1000)}
                    title="تنظیم به همین لحظه (+۱ ثانیه)"
                    aria-label="تنظیم زمان شروع به الان"
                  >
                    <Clock size={13} className="text-[var(--accent-fg)]" />
                  </Button>
                  <Button
                    variant="secondary"
                    size="icon"
                    onClick={() => setStartTime((t) => shiftTimeMs(t, 100))}
                    title="افزایش ۱۰۰ میلی‌ثانیه"
                    aria-label="افزایش زمان شروع"
                  >
                    <Plus size={13} />
                  </Button>
                </div>
              </div>

              <div className="grid grid-cols-12 items-center gap-2">
                <label className="col-span-4 text-[var(--fg-muted)]">زمان پایان:</label>
                <div className="col-span-8 flex items-center gap-1">
                  <Input
                    dir="ltr"
                    className="h-8 flex-1 font-mono tabular-nums text-center"
                    value={endTime}
                    onChange={(e) => setEndTime(e.target.value)}
                  />
                  <Button
                    variant="secondary"
                    size="icon"
                    onClick={() => setEndTime((t) => shiftTimeMs(t, -100))}
                    aria-label="کاهش زمان پایان"
                  >
                    <Minus size={13} />
                  </Button>
                  <Button
                    variant="secondary"
                    size="icon"
                    onClick={() => setTimeToNow(setEndTime, 10_000)}
                    title="تنظیم به ۱۰ ثانیه بعد"
                    aria-label="تنظیم زمان پایان"
                  >
                    <Clock size={13} className="text-[var(--alchemy-fg)]" />
                  </Button>
                  <Button
                    variant="secondary"
                    size="icon"
                    onClick={() => setEndTime((t) => shiftTimeMs(t, 100))}
                    aria-label="افزایش زمان پایان"
                  >
                    <Plus size={13} />
                  </Button>
                </div>
              </div>

              <div className="flex items-center justify-between py-0.5">
                <span className="text-[var(--fg)]">ارسال رگباری:</span>
                <Switch
                  checked={burstEnabled}
                  onChange={setBurstEnabled}
                  ariaLabel="ارسال رگباری"
                />
              </div>

              <div className="grid grid-cols-12 items-center gap-2">
                <label className="col-span-4 text-[var(--fg-muted)]">فاصله زمانی ارسال‌ها:</label>
                <div className="col-span-8 flex items-center gap-1.5">
                  <Input
                    type="number"
                    dir="ltr"
                    className="h-8 flex-1 tabular-nums"
                    value={intervalValue}
                    onChange={(e) => setIntervalValue(Math.max(1, Number(e.target.value)))}
                  />
                  <Select
                    className="w-28"
                    value={intervalUnit}
                    onChange={(e) => setIntervalUnit(e.target.value as "ms" | "s")}
                  >
                    <option value="ms">میلی ثانیه</option>
                    <option value="s">ثانیه</option>
                  </Select>
                </div>
              </div>

              <div className="grid grid-cols-12 items-center gap-2">
                <label className="col-span-4 text-[var(--fg-muted)]">اعمال فاصله بین:</label>
                <div className="col-span-8 flex items-center gap-1.5">
                  <Select
                    className="w-28"
                    value={staggerScope}
                    onChange={(e) => setStaggerScope(e.target.value as StaggerScope)}
                  >
                    <option value="platforms">پلتفرم‌ها</option>
                    <option value="accounts">حساب‌ها</option>
                  </Select>
                  <Input
                    type="number"
                    dir="ltr"
                    className="h-8 flex-1 tabular-nums"
                    value={staggerMs}
                    onChange={(e) => setStaggerMs(Math.max(0, Number(e.target.value)))}
                  />
                  <span className="text-[11px] text-[var(--fg-muted)] whitespace-nowrap">میلی ثانیه</span>
                </div>
              </div>

              <div className="grid grid-cols-12 items-center gap-2">
                <label className="col-span-4 text-[var(--fg-muted)]">افزایش/کاهش حجم سفارش:</label>
                <div className="col-span-8 flex items-center gap-1.5">
                  <Select
                    className="w-28"
                    value={volumeStepMode}
                    onChange={(e) => setVolumeStepMode(e.target.value as VolumeStepMode)}
                  >
                    <option value="disabled">غیرفعال</option>
                    <option value="increment">افزایش (+۱)</option>
                    <option value="decrement">کاهش (-۱)</option>
                  </Select>
                  <span className="text-[11px] text-[var(--fg-muted)] whitespace-nowrap">بازنشانی بعد از:</span>
                  <Input
                    type="number"
                    dir="ltr"
                    className="h-8 w-20 tabular-nums"
                    value={volumeResetAfter}
                    onChange={(e) => setVolumeResetAfter(Math.max(1, Number(e.target.value)))}
                  />
                </div>
              </div>

              <div className="grid grid-cols-12 items-center gap-2">
                <label className="col-span-4 text-[var(--fg-muted)]">توقف بعد از:</label>
                <div className="col-span-8 flex items-center gap-1.5">
                  <Input
                    type="number"
                    dir="ltr"
                    className="h-8 flex-1 tabular-nums"
                    value={stopAfterCount}
                    onChange={(e) => setStopAfterCount(Math.max(1, Number(e.target.value)))}
                  />
                  <Select
                    className="w-28"
                    value={stopAfterUnit}
                    onChange={(e) => setStopAfterUnit(e.target.value as StopAfterUnit)}
                  >
                    <option value="orders">ارسال</option>
                    <option value="seconds">ثانیه</option>
                  </Select>
                </div>
              </div>

              <div className="grid grid-cols-12 items-center gap-2">
                <label className="col-span-5 text-[var(--fg-muted)]">توقف بعد از نشستن سفارش در کارگزاری:</label>
                <div className="col-span-7">
                  <Select
                    value={stopOnAccept}
                    onChange={(e) => setStopOnAccept(e.target.value as StopOnAcceptMode)}
                  >
                    <option value="none">عدم توقف</option>
                    <option value="per_account">توقف همان حساب</option>
                    <option value="all_accounts">توقف همه حساب‌ها</option>
                  </Select>
                </div>
              </div>

              <div className="grid grid-cols-12 items-center gap-2">
                <div className="col-span-5 flex items-center justify-between pl-2">
                  <span className="text-[var(--fg)]">ارسال سفارش گرم‌کردن:</span>
                  <Switch
                    checked={warmupEnabled}
                    onChange={setWarmupEnabled}
                    ariaLabel="ارسال سفارش گرم‌کردن"
                  />
                </div>
                <div className="col-span-7 flex items-center gap-1.5">
                  <Input
                    type="number"
                    dir="ltr"
                    className="h-8 flex-1 tabular-nums"
                    value={warmupBeforeMs}
                    onChange={(e) => setWarmupBeforeMs(Math.max(100, Number(e.target.value)))}
                  />
                  <span className="text-[11px] text-[var(--fg-muted)] whitespace-nowrap">
                    میلی ثانیه قبل از شروع
                  </span>
                </div>
              </div>
            </div>
          </section>
        </div>

        {/* ROW 3: Middle Action Bar */}
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-2.5 shrink-0">
          <div className="flex flex-wrap items-center gap-2">
            <Button variant="secondary" className="flex-1" onClick={handleAssignCurrentAccount}>
              <Check size={14} className="text-[var(--accent-fg)]" />
              اعمال سفارش برای این حساب
            </Button>
            <Button
              variant="secondary"
              size="sm"
              className="h-9"
              onClick={() => handleAssignAllAccounts(false)}
              title="اعمال سفارش مشابه برای تمام حساب‌ها"
            >
              برای همه
            </Button>
            <Button
              variant="alchemy"
              size="sm"
              className="h-9"
              onClick={() => handleAssignAllAccounts(true)}
              title="اعمال برای همه بر اساس قدرت خرید"
            >
              بر اساس قدرت خرید
            </Button>
            <Button variant="secondary" className="flex-1" onClick={handleFireOnce}>
              <Send size={13} className="text-[var(--alchemy-fg)]" />
              ارسال یکبار سفارشات ({assignedCount} حساب تنظیم شده)
            </Button>
          </div>

          <div className="flex items-center gap-2">
            <Button
              variant={runningSchedule ? "sell" : "primary"}
              className="flex-1"
              onClick={handleToggleSchedule}
            >
              {runningSchedule ? (
                <>
                  <Square size={14} /> توقف زمان‌بندی
                </>
              ) : (
                <>
                  <Clock size={14} /> اعمال زمان‌بندی
                </>
              )}
            </Button>
            <Button variant="secondary" className="w-40" onClick={() => setBrokersModalOpen(true)}>
              <Gauge size={14} className="text-[var(--accent-fg)]" />
              سنجش تأخیر
            </Button>
          </div>
        </div>

        {/* ROW 4: Bottom Live Log Panel */}
        <section
          style={{ boxShadow: "var(--shadow-card)" }}
          className="flex flex-1 min-h-0 rounded-xl border border-[var(--border)] bg-[var(--surface)] overflow-hidden"
        >
          <div className="flex w-10 shrink-0 flex-col items-center gap-1.5 border-l border-[var(--border-soft)] bg-[var(--surface-alt)] py-2">
            <Button
              variant="ghost"
              size="icon"
              onClick={handleClearLogs}
              title="پاک کردن لاگ‌ها"
              aria-label="پاک کردن لاگ‌ها"
            >
              <Eraser size={14} />
            </Button>
            <Button
              variant={autoScroll ? "alchemy" : "ghost"}
              size="icon"
              onClick={() => setAutoScroll((v) => !v)}
              title="اسکرول خودکار"
              aria-label="اسکرول خودکار"
            >
              <ArrowDownToLine size={14} />
            </Button>
            <Button
              variant="ghost"
              size="icon"
              onClick={handleExportLogs}
              title="ذخیره / کپی لاگ‌ها"
              aria-label="کپی لاگ‌ها"
            >
              <Save size={14} />
            </Button>
          </div>

          <div ref={logContainerRef} className="flex-1 overflow-auto">
            <table className="w-full text-xs">
              <thead className="sticky top-0 bg-[var(--surface-alt)] text-[var(--fg-muted)] z-10">
                <tr className="border-b border-[var(--border)]">
                  <th className="w-28 p-2 text-right font-medium">زمان</th>
                  <th className="p-2 text-right font-medium">متن</th>
                  <th className="w-24 p-2 text-right font-medium">مدت</th>
                  <th className="w-32 p-1.5 text-right font-medium">
                    <Select
                      value={logFilter}
                      onChange={(e) => setLogFilter(e.target.value as LogFilter)}
                      className="h-6 text-[11px]"
                      aria-label="فیلتر نوع پیام"
                    >
                      <option value="all">نوع پیام (همه)</option>
                      <option value="success">موفق</option>
                      <option value="failed">خطا / ناموفق</option>
                    </Select>
                  </th>
                </tr>
              </thead>
              <tbody className="divide-y divide-[var(--border-soft)]">
                {filteredLogs.map((log) => (
                  <tr key={log.id} className="hover:bg-[var(--surface-hover)]">
                    <td className="p-2 font-mono text-[var(--fg-muted)] tabular-nums" dir="ltr">
                      {new Date(log.timestamp).toLocaleTimeString("fa-IR")}
                    </td>
                    <td className="p-2 text-[var(--fg)]">
                      <span className="font-semibold">{log.account_title}</span>{" "}
                      <span className="text-[var(--fg-muted)]">
                        ({brokerMap[log.broker]?.display_name_fa ?? log.broker})
                      </span>{" "}
                      — {log.message}
                    </td>
                    <td className="p-2 font-mono tabular-nums text-[var(--alchemy-fg)]">
                      {log.latency_ms} ms
                    </td>
                    <td className="p-2">
                      <Badge variant={log.success ? "success" : "danger"}>
                        {log.success ? (log.dry_run ? "شبیه‌ساز موفق" : "موفق") : "خطا"}
                      </Badge>
                    </td>
                  </tr>
                ))}
                {filteredLogs.length === 0 && (
                  <tr>
                    <td colSpan={4} className="p-8 text-center text-[var(--fg-subtle)]">
                      <Activity size={16} className="mx-auto mb-1 opacity-60" />
                      رویدادی ثبت نشده است. با دکمه «ارسال یکبار سفارشات» یا «اعمال زمان‌بندی» تست کنید.
                    </td>
                  </tr>
                )}
              </tbody>
            </table>
          </div>
        </section>
      </main>

      {/* ROW 5: Bottom Status Footer (with isolated LiveClock + customizable NTP server) */}
      <footer className="flex shrink-0 items-center justify-between border-t border-[var(--border)] bg-[var(--surface)] px-3.5 py-1.5 text-[11px]">
        <div className="flex items-center gap-2">
          <span className="text-[var(--fg-muted)]">ساعت:</span>
          <LiveClock offsetMs={ntpOffsetMs} />
          <button
            type="button"
            onClick={handleSyncNtp}
            className="inline-flex items-center gap-1 rounded border border-[var(--border)] bg-[var(--surface-alt)] px-2 py-0.5 text-[10px] text-[var(--fg-muted)] hover:text-[var(--fg)] cursor-pointer"
            title="همگام‌سازی مجدد ساعت با سرور NTP"
          >
            <RefreshCw size={10} />
            {ntpSynced ? `همگام (${ntpOffsetMs}ms)` : "همگام‌سازی NTP"}
          </button>
          <button
            type="button"
            onClick={() => {
              setNtpInput(ntpServer);
              setNtpModalOpen(true);
            }}
            className="inline-flex items-center gap-1 rounded border border-[var(--border)] bg-[var(--surface-alt)] px-2 py-0.5 text-[10px] text-[var(--alchemy-fg)] hover:opacity-90 cursor-pointer"
            title="تغییر سرور NTP"
          >
            <Globe size={10} />
            <span dir="ltr">{ntpServer}</span>
          </button>
        </div>

        <div className="text-[var(--fg-subtle)] hidden sm:block">
          Alchimist Clean-Room Engine · Rust + Tauri v2
        </div>

        <div className="flex items-center gap-2">
          <span className="text-[var(--fg-muted)]">نسخه:</span>
          <Badge variant="alchemy">0.4.0</Badge>
        </div>
      </footer>

      {/* MODAL: مدیریت لیست حساب‌ها + جایگاه و ردیف سفارش‌ها + ویرایش/لغو */}
      <Modal
        open={accountsModalOpen}
        title="مدیریت حساب‌ها و سفارش‌های ارسالی"
        maxWidth="max-w-5xl"
        onClose={() => setAccountsModalOpen(false)}
      >
        <div className="space-y-3">
          {/* Sub-tabs inside Accounts modal */}
          <div className="flex items-center justify-between border-b border-[var(--border-soft)] pb-2">
            <div className="flex items-center gap-2">
              <Button
                variant={accountsModalTab === "accounts" ? "primary" : "secondary"}
                size="sm"
                onClick={() => setAccountsModalTab("accounts")}
              >
                <Users size={13} /> لیست حساب‌ها ({accounts.length})
              </Button>
              <Button
                variant={accountsModalTab === "orders" ? "primary" : "secondary"}
                size="sm"
                onClick={() => {
                  refreshActiveOrders();
                  setAccountsModalTab("orders");
                }}
              >
                <ListOrdered size={13} /> جایگاه و ردیف سفارش‌ها ({openOrdersCount} باز)
              </Button>
            </div>
            {accountsModalTab === "orders" && (
              <div className="flex items-center gap-2">
                <Select
                  className="h-8 w-44"
                  value={ordersAccountFilter}
                  onChange={(e) => setOrdersAccountFilter(e.target.value)}
                  aria-label="فیلتر حساب"
                >
                  <option value="all">همه حساب‌ها</option>
                  {accounts.map((a) => (
                    <option key={a.id} value={a.id}>
                      {a.title}
                    </option>
                  ))}
                </Select>
                <Button variant="alchemy" size="sm" onClick={handleRefreshQueues}>
                  <RefreshCw size={12} /> استعلام جایگاه صف
                </Button>
              </div>
            )}
          </div>

          {accountsModalTab === "accounts" && (
            <>
              <div className="grid grid-cols-1 sm:grid-cols-4 gap-2 rounded-lg border border-[var(--border-soft)] bg-[var(--surface-alt)] p-2.5">
                <Input
                  value={newAccTitle}
                  onChange={(e) => setNewAccTitle(e.target.value)}
                  placeholder="عنوان حساب جدید"
                  className="h-8"
                />
                <Input
                  value={newAccCat}
                  onChange={(e) => setNewAccCat(e.target.value)}
                  placeholder="دسته‌بندی"
                  className="h-8"
                />
                <Input
                  type="number"
                  dir="ltr"
                  value={newAccBp}
                  onChange={(e) => setNewAccBp(Number(e.target.value))}
                  placeholder="قدرت خرید"
                  className="h-8 tabular-nums"
                />
                <Button
                  variant="primary"
                  size="sm"
                  onClick={async () => {
                    if (!newAccTitle.trim()) {
                      notify("عنوان حساب را وارد کنید");
                      return;
                    }
                    await invoke("upsert_account", {
                      input: {
                        title: newAccTitle.trim(),
                        category: newAccCat.trim() || "پیش‌فرض",
                        broker: barBroker,
                        username: barUsername.trim() || `user_${accounts.length + 1}`,
                        password: barPassword || "demo",
                        buying_power: newAccBp,
                        enabled: true,
                      },
                    });
                    setNewAccTitle("");
                    await loadAll();
                    notify("حساب اضافه شد");
                  }}
                >
                  <Plus size={13} /> افزودن سریع
                </Button>
              </div>

              <div className="max-h-72 overflow-auto rounded-lg border border-[var(--border)]">
                <table className="w-full text-xs">
                  <thead className="bg-[var(--surface-alt)] text-[var(--fg-muted)]">
                    <tr>
                      <th className="p-2 text-right">عنوان</th>
                      <th className="p-2 text-right">کارگزاری</th>
                      <th className="p-2 text-right">قدرت خرید</th>
                      <th className="p-2 text-right">سفارش تنظیم‌شده</th>
                      <th className="p-2 text-right">سفارش‌های باز</th>
                      <th className="p-2 text-left">عملیات</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-[var(--border-soft)]">
                    {accounts.map((acc, i) => {
                      const accOpenCount = activeOrders.filter(
                        (o) => o.account_id === acc.id && o.status === "open"
                      ).length;
                      return (
                        <tr key={acc.id} className="hover:bg-[var(--surface-hover)]">
                          <td className="p-2">
                            <button
                              type="button"
                              className="font-medium text-[var(--fg)] hover:text-[var(--accent-fg)] cursor-pointer"
                              onClick={() => {
                                setActiveAccountIdx(i);
                                syncBarFromAccount(acc);
                                setAccountsModalOpen(false);
                              }}
                            >
                              {acc.title}
                            </button>
                            <div className="text-[10px] text-[var(--fg-subtle)]">{acc.category}</div>
                          </td>
                          <td className="p-2">
                            {brokerMap[acc.broker]?.display_name_fa ?? acc.broker}
                          </td>
                          <td className="p-2 tabular-nums text-[var(--alchemy-fg)]">
                            {acc.buying_power.toLocaleString("fa-IR")}
                          </td>
                          <td className="p-2">
                            <Badge variant={assignedOrders[acc.id] ? "success" : "neutral"}>
                              {assignedOrders[acc.id]
                                ? assignedOrders[acc.id].symbol_name
                                : "تنظیم نشده"}
                            </Badge>
                          </td>
                          <td className="p-2">
                            <button
                              type="button"
                              onClick={() => {
                                setOrdersAccountFilter(acc.id);
                                setAccountsModalTab("orders");
                                refreshActiveOrders();
                              }}
                              className="cursor-pointer"
                            >
                              <Badge variant={accOpenCount > 0 ? "alchemy" : "neutral"}>
                                {accOpenCount} سفارش
                              </Badge>
                            </button>
                          </td>
                          <td className="p-2 text-left">
                            <div className="inline-flex gap-1">
                              <Button
                                variant="secondary"
                                size="sm"
                                onClick={() => handleLoginAccounts([acc.id])}
                              >
                                ورود
                              </Button>
                              <Button
                                variant="danger"
                                size="sm"
                                onClick={async () => {
                                  await invoke("delete_account", { accountId: acc.id });
                                  await loadAll();
                                }}
                                aria-label={`حذف ${acc.title}`}
                              >
                                <Trash2 size={12} />
                              </Button>
                            </div>
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>

              <div className="flex justify-between">
                <Button
                  variant="primary"
                  size="sm"
                  onClick={() => handleLoginAccounts(accounts.map((a) => a.id))}
                >
                  <LogIn size={13} /> ورود هم‌زمان همه حساب‌ها
                </Button>
                <Button variant="secondary" size="sm" onClick={() => setAccountsModalOpen(false)}>
                  بستن
                </Button>
              </div>
            </>
          )}

          {accountsModalTab === "orders" && (
            <div className="max-h-96 overflow-auto rounded-lg border border-[var(--border)]">
              <table className="w-full text-xs">
                <thead className="sticky top-0 bg-[var(--surface-alt)] text-[var(--fg-muted)] z-10">
                  <tr>
                    <th className="p-2 text-right">حساب / کارگزاری</th>
                    <th className="p-2 text-right">نماد</th>
                    <th className="p-2 text-right">جهت</th>
                    <th className="p-2 text-right">قیمت</th>
                    <th className="p-2 text-right">حجم</th>
                    <th className="p-2 text-right">ردیف تابلو</th>
                    <th className="p-2 text-right">جایگاه در صف</th>
                    <th className="p-2 text-right">وضعیت</th>
                    <th className="p-2 text-left">ویرایش / لغو</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-[var(--border-soft)]">
                  {filteredActiveOrders.map((ord) => {
                    const isEditing = editingOrderId === ord.order_id;
                    const isClosed =
                      ord.status === "cancelled" || ord.status === "rejected" || ord.status === "filled";
                    return (
                      <tr key={ord.order_id} className="hover:bg-[var(--surface-hover)]">
                        <td className="p-2">
                          <div className="font-medium">{ord.account_title}</div>
                          <div className="text-[10px] text-[var(--fg-subtle)]">
                            {brokerMap[ord.broker]?.display_name_fa ?? ord.broker}
                          </div>
                        </td>
                        <td className="p-2 font-medium">{ord.symbol_name}</td>
                        <td className="p-2">
                          <Badge variant={ord.side === "buy" ? "success" : "danger"}>
                            {ord.side === "buy" ? "خرید" : "فروش"}
                          </Badge>
                        </td>
                        <td className="p-2 tabular-nums">
                          {isEditing ? (
                            <Input
                              type="number"
                              dir="ltr"
                              className="h-7 w-24 tabular-nums"
                              value={editOrderPrice}
                              onChange={(e) => setEditOrderPrice(Number(e.target.value))}
                            />
                          ) : (
                            ord.price.toLocaleString("fa-IR")
                          )}
                        </td>
                        <td className="p-2 tabular-nums">
                          {isEditing ? (
                            <Input
                              type="number"
                              dir="ltr"
                              className="h-7 w-24 tabular-nums"
                              value={editOrderQty}
                              onChange={(e) => setEditOrderQty(Number(e.target.value))}
                            />
                          ) : (
                            ord.quantity.toLocaleString("fa-IR")
                          )}
                        </td>
                        <td className="p-2">
                          {ord.order_book_row ? (
                            <Badge variant="neutral" className="tabular-nums">
                              ردیف {ord.order_book_row}
                            </Badge>
                          ) : (
                            "—"
                          )}
                        </td>
                        <td className="p-2 tabular-nums">
                          {ord.queue_position && ord.queue_total ? (
                            <Badge variant="alchemy">
                              {ord.queue_position.toLocaleString("fa-IR")} از{" "}
                              {ord.queue_total.toLocaleString("fa-IR")}
                            </Badge>
                          ) : (
                            "—"
                          )}
                        </td>
                        <td className="p-2">
                          <Badge
                            variant={
                              ord.status === "open"
                                ? "success"
                                : ord.status === "cancelled"
                                  ? "warning"
                                  : "danger"
                            }
                          >
                            {ord.status === "open"
                              ? "باز در صف"
                              : ord.status === "cancelled"
                                ? "لغو شده"
                                : ord.status === "filled"
                                  ? "انجام شده"
                                  : "رد شده"}
                          </Badge>
                        </td>
                        <td className="p-2 text-left">
                          {isEditing ? (
                            <div className="inline-flex gap-1">
                              <Button
                                variant="primary"
                                size="sm"
                                className="h-7"
                                onClick={() => handleSaveOrderEdit(ord.order_id)}
                              >
                                <Check size={12} /> ثبت
                              </Button>
                              <Button
                                variant="ghost"
                                size="sm"
                                className="h-7"
                                onClick={() => setEditingOrderId(null)}
                              >
                                <X size={12} />
                              </Button>
                            </div>
                          ) : (
                            <div className="inline-flex gap-1">
                              <Button
                                variant="secondary"
                                size="sm"
                                className="h-7"
                                disabled={isClosed}
                                onClick={() => {
                                  setEditingOrderId(ord.order_id);
                                  setEditOrderPrice(ord.price);
                                  setEditOrderQty(ord.quantity);
                                }}
                                title="ویرایش قیمت یا حجم"
                              >
                                <Edit3 size={12} /> ویرایش
                              </Button>
                              <Button
                                variant="danger"
                                size="sm"
                                className="h-7"
                                disabled={isClosed}
                                onClick={() => handleCancelOrder(ord.order_id)}
                                title="لغو سفارش"
                              >
                                <X size={12} /> لغو
                              </Button>
                            </div>
                          )}
                        </td>
                      </tr>
                    );
                  })}
                  {filteredActiveOrders.length === 0 && (
                    <tr>
                      <td colSpan={9} className="p-8 text-center text-[var(--fg-subtle)]">
                        سفارش فعالی ثبت نشده است. با «ارسال یکبار سفارشات» یا «اعمال زمان‌بندی» سفارش ارسال کنید.
                      </td>
                    </tr>
                  )}
                </tbody>
              </table>
            </div>
          )}
        </div>
      </Modal>

      {/* MODAL: تنظیم سرور NTP */}
      <Modal
        open={ntpModalOpen}
        title="تنظیم و همگام‌سازی سرور NTP"
        maxWidth="max-w-md"
        onClose={() => setNtpModalOpen(false)}
      >
        <div className="space-y-3">
          <div className="space-y-1">
            <label className="text-[11px] text-[var(--fg-muted)]">
              آدرس سرور NTP (مثال: ir.pool.ntp.org یا host:port):
            </label>
            <Input
              dir="ltr"
              className="font-mono"
              value={ntpInput}
              onChange={(e) => setNtpInput(e.target.value)}
              placeholder="pool.ntp.org"
            />
          </div>

          <div className="space-y-1">
            <span className="text-[11px] text-[var(--fg-muted)]">پیشنهادهای سریع:</span>
            <div className="flex flex-wrap gap-1.5">
              {NTP_PRESETS.map((preset) => (
                <button
                  key={preset}
                  type="button"
                  onClick={() => setNtpInput(preset)}
                  className={cn(
                    "rounded-md border px-2 py-1 text-[11px] font-mono cursor-pointer transition-colors",
                    ntpInput === preset
                      ? "border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--accent-fg)]"
                      : "border-[var(--border)] bg-[var(--surface-alt)] text-[var(--fg-muted)] hover:text-[var(--fg)]"
                  )}
                >
                  {preset}
                </button>
              ))}
            </div>
          </div>

          <div className="flex items-center gap-2 pt-1">
            <Button variant="primary" onClick={() => handleSaveNtpServer(ntpInput)}>
              <Check size={13} /> ذخیره و همگام‌سازی
            </Button>
            <Button variant="secondary" onClick={() => setNtpModalOpen(false)}>
              انصراف
            </Button>
          </div>
        </div>
      </Modal>

      {/* MODAL: ۲۲ کارگزاری و سنجش تأخیر */}
      <Modal
        open={brokersModalOpen}
        title="تنظیمات ۲۲ کارگزاری و سنجش تأخیر"
        maxWidth="max-w-5xl"
        onClose={() => setBrokersModalOpen(false)}
      >
        <div className="space-y-3">
          <div className="flex items-center justify-between gap-2">
            <div className="relative w-64">
              <Search
                size={13}
                className="pointer-events-none absolute right-2.5 top-2.5 text-[var(--fg-subtle)]"
              />
              <Input
                value={brokerSearch}
                onChange={(e) => setBrokerSearch(e.target.value)}
                placeholder="جستجوی کارگزاری..."
                className="h-8 pr-8"
              />
            </div>
            <Button variant="alchemy" size="sm" disabled={pingingAll} onClick={handlePingAll}>
              <RefreshCw size={13} className={pingingAll ? "animate-spin" : ""} />
              {pingingAll ? "در حال سنجش..." : "سنجش تأخیر همه"}
            </Button>
          </div>

          <div className="max-h-96 overflow-auto rounded-lg border border-[var(--border)]">
            <table className="w-full text-xs">
              <thead className="sticky top-0 bg-[var(--surface-alt)] text-[var(--fg-muted)]">
                <tr>
                  <th className="p-2 text-right">کارگزاری</th>
                  <th className="p-2 text-right">پروتکل</th>
                  <th className="p-2 text-right">آدرس سرور (Base URL)</th>
                  <th className="p-2 text-right">توکن / هدر نشست (اختیاری)</th>
                  <th className="p-2 text-center">Dry-Run</th>
                  <th className="p-2 text-right">تأخیر</th>
                  <th className="p-2 text-left">ذخیره</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-[var(--border-soft)]">
                {filteredBrokerConfigs.map((cfg) => {
                  const idx = brokerConfigs.findIndex((c) => c.broker === cfg.broker);
                  const lat = latencies[cfg.broker];
                  return (
                    <tr key={cfg.broker}>
                      <td className="p-2 font-medium">
                        {brokerMap[cfg.broker]?.display_name_fa ?? cfg.broker}
                      </td>
                      <td className="p-2">
                        <Select
                          className="h-7 w-32 text-[11px]"
                          value={cfg.protocol ?? "generic_rest"}
                          onChange={(e) => {
                            const copy = [...brokerConfigs];
                            copy[idx] = {
                              ...cfg,
                              protocol: e.target.value as BrokerProtocol,
                            };
                            setBrokerConfigs(copy);
                          }}
                        >
                          <option value="tadbir_online_plus">تدبیر / آنلاین‌پلاس</option>
                          <option value="exir_rayan">اکسیر / رایان</option>
                          <option value="mofid_easy_trader">مفید / ایزی‌تریدر</option>
                          <option value="agah_asa">آگاه / آسا</option>
                          <option value="generic_rest">REST عمومی</option>
                        </Select>
                      </td>
                      <td className="p-2">
                        <Input
                          dir="ltr"
                          className="h-7 font-mono"
                          value={cfg.base_url}
                          onChange={(e) => {
                            const copy = [...brokerConfigs];
                            copy[idx] = { ...cfg, base_url: e.target.value };
                            setBrokerConfigs(copy);
                          }}
                        />
                      </td>
                      <td className="p-2">
                        <Input
                          dir="ltr"
                          className="h-7 font-mono"
                          placeholder="Bearer ... یا Cookie: ..."
                          value={cfg.custom_auth_header ?? ""}
                          onChange={(e) => {
                            const copy = [...brokerConfigs];
                            copy[idx] = {
                              ...cfg,
                              custom_auth_header: e.target.value || null,
                            };
                            setBrokerConfigs(copy);
                          }}
                        />
                      </td>
                      <td className="p-2 text-center">
                        <input
                          type="checkbox"
                          className="h-4 w-4 accent-[#D97706] cursor-pointer"
                          checked={cfg.dry_run}
                          onChange={(e) => {
                            const copy = [...brokerConfigs];
                            copy[idx] = { ...cfg, dry_run: e.target.checked };
                            setBrokerConfigs(copy);
                          }}
                        />
                      </td>
                      <td className="p-2">
                        <div className="inline-flex items-center gap-1.5">
                          <Button
                            variant="secondary"
                            size="sm"
                            className="h-7"
                            onClick={() => handleMeasureLatency(cfg.broker)}
                          >
                            پینگ
                          </Button>
                          {lat && (
                            <Badge
                              variant={
                                !lat.reachable
                                  ? "danger"
                                  : (lat.rtt_ms ?? 999) < 120
                                    ? "success"
                                    : "warning"
                              }
                              className="tabular-nums"
                            >
                              {lat.rtt_ms != null ? `${lat.rtt_ms}ms` : "خطا"}
                            </Badge>
                          )}
                        </div>
                      </td>
                      <td className="p-2 text-left">
                        <Button
                          variant="primary"
                          size="sm"
                          className="h-7"
                          onClick={async () => {
                            await invoke("save_broker_config", { config: cfg });
                            notify("ذخیره شد");
                          }}
                        >
                          ذخیره
                        </Button>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        </div>
      </Modal>

      {/* MODAL: کپچای دستی */}
      <Modal
        open={Boolean(captchaModal)}
        title="ورود دستی کد امنیتی (CAPTCHA)"
        onClose={() => setCaptchaModal(null)}
      >
        {captchaModal && (
          <div className="space-y-3">
            <p className="text-xs text-[var(--fg-muted)]">
              حساب: <strong className="text-[var(--fg)]">{captchaModal.accountTitle}</strong> —{" "}
              {captchaModal.detail}
            </p>
            {captchaModal.imageBase64 && (
              <img
                src={`data:image/png;base64,${captchaModal.imageBase64}`}
                alt="کد امنیتی"
                className="max-w-full rounded border border-[var(--border)]"
              />
            )}
            <Input
              value={captchaInput}
              onChange={(e) => setCaptchaInput(e.target.value)}
              placeholder="کد تصویر را دستی وارد کنید"
            />
            <div className="flex gap-2">
              <Button
                variant="primary"
                onClick={() => {
                  const id = captchaModal.accountId;
                  setCaptchaModal(null);
                  handleLoginAccounts([id], { [id]: captchaInput });
                }}
              >
                ارسال
              </Button>
              <Button variant="secondary" onClick={() => setCaptchaModal(null)}>
                انصراف
              </Button>
            </div>
          </div>
        )}
      </Modal>

      {/* MODAL: بکاپ */}
      <Modal
        open={backupText !== null}
        title="پشتیبان‌گیری و بازیابی (JSON)"
        maxWidth="max-w-2xl"
        onClose={() => setBackupText(null)}
      >
        {backupText !== null && (
          <div className="space-y-3">
            <textarea
              dir="ltr"
              rows={11}
              className="w-full rounded-lg border border-[var(--border)] bg-[var(--input-bg)] p-3 font-mono text-xs text-[var(--fg)]"
              value={backupText}
              onChange={(e) => setBackupText(e.target.value)}
            />
            <div className="flex gap-2">
              <Button
                variant="primary"
                onClick={async () => {
                  const c = await invoke<number>("import_backup", { json: backupText });
                  setBackupText(null);
                  await loadAll();
                  notify(`${c} حساب بازیابی شد`);
                }}
              >
                <Upload size={14} /> بازیابی
              </Button>
              <Button
                variant="secondary"
                onClick={() => {
                  navigator.clipboard?.writeText(backupText);
                  notify("کپی شد");
                }}
              >
                <Copy size={14} /> کپی
              </Button>
            </div>
          </div>
        )}
      </Modal>

      {toast && (
        <div
          role="status"
          aria-live="polite"
          className="fixed bottom-10 left-4 z-50 flex items-center gap-2 rounded-xl border border-[var(--accent-border)] bg-[var(--surface)] px-3.5 py-2 text-xs text-[var(--fg)] shadow-2xl"
        >
          <CheckCircle2 size={14} className="text-[var(--accent-fg)]" />
          <span>{toast}</span>
        </div>
      )}
    </div>
  );
}
