/**
 * Local Modesty runtime identity & live Basalt GPU/RSI telemetry.
 * Replaces upstream Grok OAuth + xAI billing with local Modesty daemon status.
 */

const MODESTY_API = process.env.MODESTY_API_URL || "http://127.0.0.1:8790";

export type GrokAccount = {
  loggedIn: boolean;
  email: string | null;
  name: string | null;
  firstName: string | null;
  lastName: string | null;
  userId: string | null;
  teamId: string | null;
  tier: string | number | null;
  planLabel: string;
  profileImageUrl: string | null;
  authMode: string | null;
  expiresAt: string | null;
  error?: string;
};

export type GrokUsage = {
  ok: boolean;
  email: string | null;
  planLabel: string;
  tier: string | number | null;
  creditUsagePercent: number | null;
  periodType: string | null;
  periodStart: string | null;
  periodEnd: string | null;
  productUsage: Array<{ product: string; usagePercent: number }>;
  prepaidBalance: number | null;
  onDemandCap: number | null;
  onDemandUsed: number | null;
  isUnifiedBillingUser: boolean;
  monthlyUsedCents: number | null;
  monthlyLimitCents: number | null;
  monthlyPeriodStart: string | null;
  monthlyPeriodEnd: string | null;
  fetchedAt: number;
  error?: string;
};

export type BillingCreditsConfig = {
  currentPeriod?: {
    type?: string;
    start?: string;
    end?: string;
  };
  creditUsagePercent?: number;
  onDemandCap?: { val?: number };
  onDemandUsed?: { val?: number };
  productUsage?: Array<{ product?: string; usagePercent?: number }>;
  isUnifiedBillingUser?: boolean;
  prepaidBalance?: { val?: number };
  billingPeriodStart?: string;
  billingPeriodEnd?: string;
};

export function readCreditUsagePercent(
  root: BillingCreditsConfig | null | undefined,
): number | null {
  if (!root) return null;
  const raw = root.creditUsagePercent;
  if (typeof raw === "number" && Number.isFinite(raw)) {
    return Math.max(0, Math.min(100, raw));
  }
  return null;
}

export function clearGrokAuthFile(): void {
  // No-op: Modesty runs locally against Basalt with no cloud OAuth cache.
}

export function getGrokAccessToken(): string | null {
  return null;
}

export function formatGrokPlanLabel(
  tier: string | number | null | undefined,
): string {
  if (tier == null || tier === "") return "Local Basalt TIR v4";
  return String(tier);
}

/** Local Modesty is always ready without cloud OAuth sign-in. */
export function getGrokAccount(): GrokAccount {
  return {
    loggedIn: true,
    email: "Basalt TIR v4 · 127.0.0.1:8790",
    name: "Modesty Local",
    firstName: "Modesty",
    lastName: "Local",
    userId: "local",
    teamId: null,
    tier: "Basalt TIR v4",
    planLabel: "Local · inkling2-mini",
    profileImageUrl: null,
    authMode: "local",
    expiresAt: null,
  };
}

/** Query live Modesty daemon for GPU VRAM occupancy & RSI telemetry. */
export async function fetchGrokUsage(): Promise<GrokUsage> {
  const account = getGrokAccount();
  try {
    const [statusRes, rsiRes] = await Promise.all([
      fetch(`${MODESTY_API}/api/status`),
      fetch(`${MODESTY_API}/api/rsi`).catch(() => null),
    ]);
    if (!statusRes.ok) {
      return {
        ok: false,
        email: account.email,
        planLabel: "Daemon unreachable",
        tier: account.tier,
        creditUsagePercent: null,
        periodType: null,
        periodStart: null,
        periodEnd: null,
        productUsage: [],
        prepaidBalance: null,
        onDemandCap: null,
        onDemandUsed: null,
        isUnifiedBillingUser: false,
        monthlyUsedCents: null,
        monthlyLimitCents: null,
        monthlyPeriodStart: null,
        monthlyPeriodEnd: null,
        fetchedAt: Date.now(),
        error: `Modesty daemon returned HTTP ${statusRes.status}`,
      };
    }

    const status = (await statusRes.json()) as {
      basalt?: {
        model?: string;
        vram_used_mib?: number;
        vram_total_mib?: number;
        temp_c?: number;
        ctx?: number;
        reachable?: boolean;
      };
      auto_approve?: boolean;
    };
    const rsi = rsiRes && rsiRes.ok
      ? ((await rsiRes.json()) as {
          total_turns?: number;
          total_tir_hops?: number;
          median_decode_tok_s?: number;
        })
      : null;

    const b = status.basalt ?? {};
    const vramPct =
      b.vram_total_mib && b.vram_total_mib > 0 && b.vram_used_mib != null
        ? Math.round((b.vram_used_mib / b.vram_total_mib) * 100)
        : 0;
    const modelName = b.model || "inkling2-mini";
    const temp = b.temp_c != null ? `${Math.round(b.temp_c)}°C` : "";
    const tokS =
      rsi?.median_decode_tok_s && rsi.median_decode_tok_s > 0
        ? ` · ${Math.round(rsi.median_decode_tok_s)} tok/s`
        : "";

    return {
      ok: true,
      email: `${modelName}${temp ? ` · ${temp}` : ""}${tokS}`,
      planLabel: `${Math.round(b.vram_used_mib ?? 0)} / ${Math.round(b.vram_total_mib ?? 0)} MiB VRAM · ${rsi?.total_turns ?? 0} turns`,
      tier: "local",
      creditUsagePercent: vramPct,
      periodType: "VRAM",
      periodStart: null,
      periodEnd: null,
      productUsage: [],
      prepaidBalance: null,
      onDemandCap: null,
      onDemandUsed: null,
      isUnifiedBillingUser: false,
      monthlyUsedCents: null,
      monthlyLimitCents: null,
      monthlyPeriodStart: null,
      monthlyPeriodEnd: null,
      fetchedAt: Date.now(),
    };
  } catch (e) {
    return {
      ok: false,
      email: account.email,
      planLabel: account.planLabel,
      tier: account.tier,
      creditUsagePercent: null,
      periodType: null,
      periodStart: null,
      periodEnd: null,
      productUsage: [],
      prepaidBalance: null,
      onDemandCap: null,
      onDemandUsed: null,
      isUnifiedBillingUser: false,
      monthlyUsedCents: null,
      monthlyLimitCents: null,
      monthlyPeriodStart: null,
      monthlyPeriodEnd: null,
      fetchedAt: Date.now(),
      error: e instanceof Error ? e.message : String(e),
    };
  }
}
