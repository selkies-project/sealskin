/**
 * Mobile shell entry (Capacitor outer window).
 *
 * Order matters: the polyfill must exist before the background script runs,
 * and the background must be loaded before the host relays bridge requests to
 * it. ES module imports evaluate in order, so `background.ts` is imported
 * after the polyfill has been installed by the top of this module.
 * @module
 */

import { Browser } from '@capacitor/browser';
import { App } from '@capacitor/app';
import { Filesystem, Directory } from '@capacitor/filesystem';
import write_blob from 'capacitor-blob-writer';
import { FileOpener } from '@capawesome-team/capacitor-file-opener';
import { CapacitorBarcodeScanner, CapacitorBarcodeScannerTypeHint, CapacitorBarcodeScannerCameraDirection } from '@capacitor/barcode-scanner';

// Import order is the load order: polyfill first, then the background
// (E2EE, JWT, pending context) which runs in this window, then the host.
import { hooks } from './polyfill-install.ts';
import '../background.ts';
import { initHost, type HostApi } from '../host.ts';
import { messageOf } from '../../lib/narrow.ts';

let hostApi: HostApi | null = null;

hooks.openExternal = async (url) => {
  try {
    await Browser.open({ url });
  } catch (e) {
    window.open(url, '_system');
  }
};
hooks.openPopup = () => {
  if (hostApi) hostApi.openPage('popup');
};

/**
 * Write a downloaded blob to the app cache and open it with the system viewer.
 * @param blob The file's bytes.
 * @param filename The name to keep it under.
 * @throws TypeError For a file that is no Blob.
 */
async function saveBlob(blob: unknown, filename: unknown): Promise<void> {
  if (!(blob instanceof Blob)) throw new TypeError('The file to open is no Blob.');
  const path = String(filename);
  await write_blob({
    path,
    directory: Directory.Cache,
    blob,
    recursive: true,
  });
  const uriResult = await Filesystem.getUri({ path, directory: Directory.Cache });
  await FileOpener.openFile({ path: uriResult.uri });
}

/**
 * Read a QR code with the camera, in the plugin's own full-screen scanner.
 * @param instructions Line shown over the camera.
 * @returns The code's text; empty when the user closed the scanner.
 */
async function scanCode(instructions: string): Promise<string> {
  try {
    const result = await CapacitorBarcodeScanner.scanBarcode({
      hint: CapacitorBarcodeScannerTypeHint.QR_CODE,
      scanInstructions: instructions,
      cameraDirection: CapacitorBarcodeScannerCameraDirection.BACK,
    });
    return (result && result.ScanResult) || '';
  } catch (e) {
    // Closing the scanner is not an error worth a message.
    if (/cancel/i.test(messageOf(e) || String(e))) return '';
    throw e;
  }
}

const started = initHost({
  saveBlob,
  scanCode,
});
hostApi = started;

void App.addListener('backButton', () => {
  const page = started.currentPage();
  // The connection page is the first one only while there is no connection to go back to.
  if (page === 'popup' || (page === 'connect' && !started.connected())) {
    void App.exitApp();
  } else {
    started.openPage('popup');
  }
});

console.log('SealSkin mobile shell loaded');
