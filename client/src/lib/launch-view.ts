/**
 * What a launch is waiting on, drawn on a page that has the launching
 * layout: the stage line, its hint, the node, the elapsed seconds, and the
 * list of stages reached. The web app's launching page and an application's
 * address page both show it.
 *
 * The page provides the elements by id: `stage`, `hint`, `node`, `elapsed`,
 * `steps`, `spinner`, `error`, `close`, and `app-logo`.
 * @module
 */

import type { Translator } from './i18n.ts';
import { fields, isTag, stringOr } from './narrow.ts';

/** What a stage says of itself. */
export interface StageDetail {
  /** The node the launch runs on. */
  node?: string;
  /** The image a node is pulling. */
  image?: string;
}

/**
 * What a stage says of itself, out of the progress the server answers.
 * @param value The progress's `detail`.
 * @returns The node and the image, each where it is a string.
 */
export function stageDetail(value: unknown): StageDetail {
  const detail = fields(value);
  return { node: stringOr(detail.node), image: stringOr(detail.image) };
}

/** The drawing of one launch. */
export interface LaunchView {
  /**
   * Show the stage a launch reached.
   * @param name The stage, as the server names it.
   * @param detail The stage's detail.
   * @param text The sentence to show in place of the stage's own.
   */
  show(name: string, detail?: StageDetail, text?: string): void;
  /**
   * End the wait with what went wrong.
   * @param message What went wrong.
   */
  fail(message: string): void;
  /** Bring the elapsed seconds up to date; once a second. */
  tick(): void;
  /**
   * Show the application's logo: a store's from the server's copy, an uploaded one through the API.
   * @param logo The logo's server path.
   */
  showLogo(logo: string): Promise<void>;
  /** Whether the wait is over. */
  done(): boolean;
  /** End the wait as reached. */
  finish(): void;
  /** The stage shown, or null before the first. */
  stage(): string | null;
}

// An installed icon's PNG, as the server sends it: base64 alone, nothing to end the data: URL.
const BASE64 = /^[A-Za-z0-9+/]+={0,2}$/;

/**
 * Draw a launch on a page that has the launching layout.
 * @param t The translator.
 * @param $ Element lookup by id.
 * @returns The drawing.
 */
export function createLaunchView(t: Translator, $: (id: string) => HTMLElement): LaunchView {
  const started = Date.now();
  const seconds = (): number => Math.round((Date.now() - started) / 1000);
  let stage: string | null = null;
  let done = false;
  let failed = false;
  // The stages reached, in order, with the second each began at.
  const steps: { text: string; at: number }[] = [];

  function stageSentence(name: string, detail: StageDetail = {}): string {
    const key = `web.launch.stages.${name}`;
    const text = t(key, { node: detail.node || '' });
    return text === key ? name : text;
  }

  function renderSteps(): void {
    $('steps').replaceChildren(...steps.map((step, i) => {
      const item = document.createElement('li');
      const label = document.createElement('span');
      const at = document.createElement('span');
      label.textContent = step.text;
      at.textContent = t('web.launch.seconds', { count: i + 1 < steps.length ? steps[i + 1].at - step.at : seconds() - step.at });
      if (i === steps.length - 1 && (failed || !done)) item.className = failed ? 'failed' : 'current';
      item.append(label, at);
      return item;
    }));
  }

  function show(name: string, detail: StageDetail = {}, text: string = stageSentence(name, detail)): void {
    $('stage').textContent = text;
    $('hint').hidden = name !== 'image';
    $('hint').textContent = name === 'image' ? t('web.launch.imageHint', { image: detail.image || '' }) : '';
    $('node').hidden = !detail.node;
    if (detail.node) $('node').textContent = t('web.launch.onNode', { node: detail.node });
    if (name !== stage) {
      stage = name;
      steps.push({ text, at: seconds() });
    } else {
      steps[steps.length - 1].text = text;
    }
    renderSteps();
  }

  function fail(message: string): void {
    if (done) return;
    done = true;
    failed = true;
    $('spinner').hidden = true;
    $('stage').textContent = t('web.launch.failed');
    $('hint').hidden = true;
    $('error').textContent = message;
    $('error').hidden = false;
    $('close').hidden = false;
    renderSteps();
  }

  function tick(): void {
    if (done) return;
    $('elapsed').textContent = t('web.launch.seconds', { count: seconds() });
    renderSteps();
  }

  /** Point the page's logo, an `img`, at a picture. */
  function setLogo(src: string): void {
    const picture = $('app-logo');
    if (isTag(picture, 'img')) picture.src = src;
  }

  async function showLogo(logo: string): Promise<void> {
    if (logo.startsWith('/api/logos/')) {
      setLogo(logo);
    } else if (logo.startsWith('/api/app_icon/')) {
      // An installed icon comes as JSON behind the sign-in.
      const response = await fetch(logo, { credentials: 'same-origin' });
      const icon: unknown = response.ok ? await response.json() : {};
      const data = fields(icon).icon_data_b64;
      if (BASE64.test(String(data || ''))) setLogo(`data:image/png;base64,${String(data)}`);
    }
  }

  return {
    show,
    fail,
    tick,
    showLogo,
    done: () => done,
    finish: () => { done = true; },
    stage: () => stage,
  };
}
