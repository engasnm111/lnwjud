import { describe, expect, it } from 'vitest';
import type { ToolCatalogItem } from '@lnwjud/ipc-contracts';
import { catalogGroups, catalogStatusCounts, filterAndSortTools, needsGroupSetup, toolControlCanEnable, toolControlEnabled } from '../src/renderer/features/tools/tool-catalog-view.js';

function item(name: string, readiness: ToolCatalogItem['readiness'], origin: ToolCatalogItem['origin'] = 'lnwjud'): ToolCatalogItem {
  return {
    name, origin, category: 'files', title: name, shortDescription: `${name} short`, longDescription: `${name} long`,
    declaredPermission: origin === 'external_mcp' ? 'UNKNOWN' : 'READ', profileDecision: origin === 'external_mcp' ? 'UNKNOWN' : 'ALLOW',
    riskMode: origin === 'external_mcp' ? 'external_unknown' : 'fixed', readiness,
    userPreference: 'default', systemEligible: true, effectiveExposed: true, stale: false, checkedAt: null,
    supportsCancel: origin === 'external_mcp' ? null : true, supportsDryRun: origin === 'external_mcp' ? null : false,
    requirements: [], remediationIds: [], inputSchema: null, searchText: [name], ...(origin === 'external_mcp' ? { serverName: 'demo' } : {}),
  };
}

const baseFilters = { origin: 'lnwjud' as const, query: '', readiness: 'all' as const, availability: 'all' as const, category: 'all' as const, permission: 'all' as const, profileDecision: 'all' as const };

describe('tool catalog renderer model', () => {
  it('counts the whole group while excluding preserved individual choices from the visibility change', () => {
    const group = { id: 'browser' as const, enabled: false, supported: true, requiresOptIn: true };
    const gated: ToolCatalogItem = {
      ...item('dom_snapshot', 'needs_setup'), toolGroup: group, systemEligible: false,
      effectiveExposed: false, readinessReason: 'setup_required',
    };
    const independent: ToolCatalogItem = {
      ...item('browser_open_url', 'ready'), toolGroup: { ...group, requiresOptIn: false }, userPreference: 'enabled',
    };
    const groups = catalogGroups([
      gated, independent,
      { ...gated, name: 'dom_click', userPreference: 'enabled' },
      { ...gated, name: 'dom_fill', userPreference: 'disabled' },
      { ...gated, name: 'external', origin: 'external_mcp' },
      { ...gated, name: 'unsupported', toolGroup: { ...group, supported: false } },
    ]);
    expect(groups.get('browser')).toEqual({ id: 'browser', size: 4, affected: 2, enabled: false, canEnable: true });
    expect(needsGroupSetup(gated)).toBe(true);
    expect(needsGroupSetup(independent)).toBe(false);
    expect(needsGroupSetup({ ...gated, profileDecision: 'DENY' })).toBe(false);
    expect(needsGroupSetup({ ...gated, toolGroup: { ...group, enabled: true } })).toBe(false);
    expect(needsGroupSetup({ ...gated, toolGroup: { ...group, supported: false } })).toBe(false);
  });

  it('sorts issues before ready tools and filters without hard-coded inventory counts', () => {
    const items = [item('ready-one', 'ready'), item('blocked-one', 'blocked'), item('setup-one', 'needs_setup')];
    expect(filterAndSortTools(items, baseFilters).map((entry) => entry.name)).toEqual(['blocked-one', 'setup-one', 'ready-one']);
    expect(catalogStatusCounts(items)).toMatchObject({ ready: 1, blocked: 1, needs_setup: 1 });
  });
  it('keeps external MCP tools separate and counts successfully discovered tools as ready', () => {
    const items = [item('read_file', 'ready'), item('remote_search', 'ready', 'external_mcp')];
    const external = filterAndSortTools(items, { ...baseFilters, origin: 'external_mcp', query: 'remote' });
    expect(external.map((entry) => entry.name)).toEqual(['remote_search']);
    expect(catalogStatusCounts(external)).toMatchObject({ ready: 1, unknown: 0 });
    expect(filterAndSortTools(items, { ...baseFilters, origin: 'lnwjud' }).map((entry) => entry.name)).toEqual(['read_file']);
  });
  it('filters user availability independently from runtime readiness', () => {
    const enabledNeedsSetup = { ...item('enabled-setup', 'needs_setup'), userPreference: 'enabled' as const, effectiveExposed: true };
    const disabledReady = { ...item('disabled-ready', 'ready'), userPreference: 'disabled' as const, effectiveExposed: false };
    const items = [enabledNeedsSetup, disabledReady];
    expect(filterAndSortTools(items, { ...baseFilters, availability: 'enabled' }).map((entry) => entry.name)).toEqual(['enabled-setup']);
    expect(filterAndSortTools(items, { ...baseFilters, availability: 'disabled' }).map((entry) => entry.name)).toEqual(['disabled-ready']);
    expect(filterAndSortTools(items, { ...baseFilters, availability: 'enabled', readiness: 'needs_setup' }).map((entry) => entry.name)).toEqual(['enabled-setup']);
  });

  it('shows effective exposure as the switch state and only allows enabling a ready eligible tool', () => {
    const gatedOverride = { ...item('codex_run', 'disabled'), userPreference: 'enabled' as const, systemEligible: false, effectiveExposed: false };
    const setupRequired = { ...item('db_inspect', 'needs_setup'), userPreference: 'disabled' as const, effectiveExposed: false };
    const readyDisabled = { ...item('read_file', 'ready'), userPreference: 'disabled' as const, effectiveExposed: false };
    expect(toolControlEnabled(gatedOverride)).toBe(false);
    expect(toolControlCanEnable(gatedOverride)).toBe(false);
    expect(toolControlCanEnable(setupRequired)).toBe(false);
    expect(toolControlCanEnable(readyDisabled)).toBe(true);
  });
});
