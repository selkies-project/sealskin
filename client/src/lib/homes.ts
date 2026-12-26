/**
 * Which home directories a launch may use where it starts. A home directory
 * lives on one node of a cluster, so a launch aimed at a node or a pool can
 * use the homes held there, the cleanroom, and an auto home that does not
 * exist yet or is held there too.
 * @module
 */

import { fields, isRecord, listOf, recordsOf, stringOr, type Fields } from './narrow.ts';

/** A GPU a node of the cluster holds. */
export interface ClusterGpu {
  /** The render node, `/dev/dri/renderD128` for one. */
  device: string;
  /** `nvidia` or `dri3`; absent from a node that does not tell the kind of its GPUs. */
  type?: string;
  driver?: string;
  name?: string;
  model?: string;
}

/** A node of the cluster, as `/api/cluster` lists it. */
export interface ClusterNode {
  id: string;
  name?: string;
  pool?: string;
  /** Whether the node answers. */
  alive?: boolean;
  gpus?: ClusterGpu[];
}

/** The `/api/cluster` answer. */
export interface Cluster {
  /** The node that answered. */
  node_id: string;
  nodes: ClusterNode[];
  /** The node that holds each of the user's home directories, by the home's name. */
  homes: Record<string, string>;
}

/** The `/api/cluster` answer as a launcher reads it: also the pools a launch may aim at, and whether the user may move a home. */
export interface LaunchCluster extends Cluster {
  pools: string[];
  can_move_homes: boolean;
  /** Sessions at once on all nodes, negative for no limit, as the server sent it. */
  session_limit: unknown;
}

/**
 * A GPU of a node, field by field.
 * @param gpu The GPU as the server lists it.
 * @returns The GPU.
 */
export const gpuOf = (gpu: Fields): ClusterGpu => ({ device: String(gpu.device), type: stringOr(gpu.type), driver: stringOr(gpu.driver), name: stringOr(gpu.name), model: stringOr(gpu.model) });

/**
 * The `/api/cluster` answer, field by field.
 * @param value The answer.
 * @returns The cluster, or null where the answer is no object or says the server is one node.
 */
export function clusterOf(value: unknown): LaunchCluster | null {
  if (!isRecord(value) || !value.clustered) return null;
  return {
    node_id: stringOr(value.node_id) || '',
    nodes: recordsOf(value.nodes).map((node) => ({ id: String(node.id), name: stringOr(node.name), pool: stringOr(node.pool), alive: Boolean(node.alive), gpus: recordsOf(node.gpus).map(gpuOf) })),
    homes: Object.fromEntries(Object.entries(fields(value.homes)).map(([home, node]) => [home, String(node)])),
    pools: listOf(value.pools).map(String),
    can_move_homes: Boolean(value.can_move_homes),
    session_limit: value.session_limit,
  };
}

/** FNV-1a over a text's UTF-16 code units, as eight hex digits. */
function shortHash(text: string): string {
  let hash = 0x811c9dc5;
  for (let i = 0; i < text.length; i++) hash = Math.imul(hash ^ text.charCodeAt(i), 0x01000193);
  return (hash >>> 0).toString(16).padStart(8, '0');
}

/**
 * The name of the per-app home directory a launch with `auto` uses. A
 * directory's name takes ASCII letters alone, so applications named in other
 * letters would share one: theirs ends in a hash of the name, unless the user
 * has the directory without it, whose files the application goes on with.
 * @param appName The application's name.
 * @param homes The user's home directories.
 * @returns The directory's name.
 */
export function autoHomeName(appName: string, homes: string[]): string {
  const name = appName.toLowerCase();
  const plain = `auto-${name.replace(/[\s_]+/g, '-').replace(/[^a-z0-9-]/g, '')}`;
  if (!/\P{ASCII}/u.test(name)) return plain;
  const own = `${plain}-${shortHash(name)}`;
  return homes.includes(plain) && !homes.includes(own) ? plain : own;
}

/**
 * The ids of the nodes a `where` choice allows, or null for any node.
 * @param cluster The `/api/cluster` answer, null outside a cluster.
 * @param where `''`, `pool:<name>`, or `node:<id>`.
 * @returns The ids, or null.
 */
export function nodesFor(cluster: Cluster | null, where: string): Set<string> | null {
  if (!cluster || !where) return null;
  const [kind, name] = where.split(/:(.*)/);
  if (kind === 'node') return new Set([name]);
  if (kind === 'pool') return new Set(cluster.nodes.filter((node) => node.pool === name).map((node) => node.id));
  return null;
}

/**
 * Whether a home choice can start where the launch goes.
 * @param cluster The `/api/cluster` answer, null outside a cluster.
 * @param nodes From `nodesFor`.
 * @param choice `auto`, `cleanroom`, or a home directory's name.
 * @param autoName The home `auto` stands for.
 * @returns True where the home is free to use there.
 */
export function homeAllowed(cluster: Cluster | null, nodes: Set<string> | null, choice: string, autoName: string): boolean {
  if (!cluster || !nodes || choice === 'cleanroom') return true;
  const holder = cluster.homes[choice === 'auto' ? autoName : choice];
  return !holder || nodes.has(holder);
}

/**
 * The home to select among the allowed ones: the one wanted, else the last
 * used, else `auto`, else the cleanroom.
 * @param allowed Whether a choice can start where the launch goes.
 * @param wanted In order of preference; empty entries are skipped.
 * @returns The choice, or undefined where none is allowed.
 */
export function bestHome(allowed: (choice: string) => boolean, ...wanted: (string | null | undefined)[]): string | undefined {
  return [...wanted, 'auto', 'cleanroom'].find((choice): choice is string => Boolean(choice && allowed(choice)));
}
