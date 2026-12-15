/**
 * What the room's page reaches that the DOM typings do not carry: what the
 * server's room route puts on the page, and the Selkies client's input
 * handler in the session's frame.
 * @module
 */

interface Window {
  /** The visitor and the room, as the room's route serves them; read field by field. */
  readonly COLLAB_DATA?: unknown;
  /** The Selkies client's input handler, in the session's frame. */
  readonly webrtcInput?: {
    send(message: string): void;
    readonly element?: Element | null;
  };
}
