/**
 * Stand-alone file picker. The chosen File is handed to the shell as a launch
 * context (structured clone carries the File) and the shell opens the popup.
 * @module
 */

import { bridge } from '../lib/bridge.ts';
import { loadTranslator, applyTranslations } from '../lib/i18n.ts';
import { announce, addMobileBackButton } from '../lib/dom.ts';
import { byId } from '../lib/elements.ts';

let selectedFile: File | null = null;

const dropZone = byId('file-drop-zone');
const fileInput = byId('file-input', 'input');
const uploadPrompt = byId('upload-prompt');
const uploadConfirm = byId('upload-confirm');
const selectedFilenameEl = byId('selected-filename');
const confirmUploadBtn = byId('confirm-upload-btn', 'button');

function resetForm(): void {
  selectedFile = null;
  uploadConfirm.style.display = 'none';
  uploadPrompt.style.display = 'block';
  dropZone.style.cursor = 'pointer';
  confirmUploadBtn.disabled = false;
}

function processFile(file: File | undefined): void {
  if (!file) return;
  selectedFile = file;
  selectedFilenameEl.textContent = file.name;
  uploadPrompt.style.display = 'none';
  uploadConfirm.style.display = 'block';
  dropZone.style.cursor = 'default';
}

async function triggerUpload(): Promise<void> {
  if (!selectedFile) return;
  confirmUploadBtn.disabled = true;
  try {
    await bridge.setContext({ action: 'file', filename: selectedFile.name, file: selectedFile }, true);
    resetForm();
  } catch (error) {
    console.error('Failed to hand the file to the shell:', error);
    confirmUploadBtn.disabled = false;
  }
}

async function init(): Promise<void> {
  const info = await announce();
  const t = await loadTranslator(info.locale);

  const header = document.querySelector('header');
  if (info.shell === 'mobile') {
    document.body.classList.add('mobile-scroll-layout');
    const desc = header && header.querySelector('[data-i18n="upload.description"]');
    if (desc instanceof HTMLElement) desc.style.display = 'none';
  }
  if (info.shell === 'mobile' && header) {
    addMobileBackButton(header, () => window.history.back()).style.fontSize = '1.5rem';
  }

  applyTranslations(document.body, t, { html: true });

  uploadPrompt.addEventListener('click', () => fileInput.click());

  fileInput.addEventListener('change', () => {
    if (fileInput.files && fileInput.files.length > 0) processFile(fileInput.files[0]);
    fileInput.value = '';
  });

  ['dragenter', 'dragover', 'dragleave', 'drop'].forEach((eventName) => {
    dropZone.addEventListener(eventName, (e) => {
      e.preventDefault();
      e.stopPropagation();
    });
  });
  ['dragenter', 'dragover'].forEach((eventName) => {
    dropZone.addEventListener(eventName, () => {
      if (uploadPrompt.style.display !== 'none') dropZone.classList.add('dragover');
    });
  });
  ['dragleave', 'drop'].forEach((eventName) => {
    dropZone.addEventListener(eventName, () => dropZone.classList.remove('dragover'));
  });
  dropZone.addEventListener('drop', (e) => {
    if (uploadPrompt.style.display !== 'none' && e.dataTransfer && e.dataTransfer.files.length > 0) {
      processFile(e.dataTransfer.files[0]);
    }
  });

  confirmUploadBtn.addEventListener('click', triggerUpload);
}

void init();
