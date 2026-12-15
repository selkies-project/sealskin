/**
 * Which home directories a launch may use where it starts. A home directory
 * lives on one node of a cluster, so a launch aimed at a node or a pool can
 * use the homes held there, the cleanroom, and an auto home that does not
 * exist yet or is held there too.
 * @module
 */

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

/** The name of the per-app home directory a launch with `auto` uses. */
export const autoHomeName = (appName: string): string => `auto-${appName.toLowerCase().replace(/[\s_]+/g, '-').replace(/[^a-z0-9-]/g, '')}`;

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
