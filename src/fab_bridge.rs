use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const FAB_HOME_URL: &str = "https://www.fab.com/";

pub const INITIALIZATION_SCRIPT: &str = r#"(() => {
  if (window.__unrealHubBridge) return;
  Object.defineProperty(window, '__unrealHubBridge', { value: true });
  const post = (message) => {
    try {
      window.ipc.postMessage(JSON.stringify(message));
    } catch (error) {
      console.warn('Unreal Hub bridge is unavailable', error);
    }
  };
  const host = location.hostname;
  if (host === 'www.fab.com' || host === 'fab.com') {
    const listingPattern = /\/listings\/([0-9a-fA-F-]{36})(?:[/?#]|$)/;
    const firstLine = (text) => (text || '').split('\n').map((line) => line.trim()).find((line) => line.length > 0) || '';
    const listingPath = (candidate) => {
      try {
        const url = new URL(candidate.href, location.href);
        return listingPattern.test(url.pathname) ? url.pathname : null;
      } catch (error) {
        return null;
      }
    };
    const listingPathsIn = (node) => new Set(Array.from(node.querySelectorAll('a[href]')).map(listingPath).filter(Boolean));
    const cardRoot = (anchor) => {
      let card = anchor;
      while (card.parentElement && card.parentElement !== document.body && listingPathsIn(card.parentElement).size <= 1) {
        card = card.parentElement;
      }
      return card;
    };
    const findDownloadButton = (card) => {
      if (!card) return null;
      const buttons = Array.from(card.querySelectorAll('button, [role="button"]'));
      const labelled = buttons.find((button) => /download|다운로드/i.test(
        [button.getAttribute('aria-label'), button.getAttribute('title'), button.textContent].join(' ')
      ));
      if (labelled) return labelled;
      return buttons.length === 1 ? buttons[0] : null;
    };
    const imageSource = (image) => {
      if (!image) return null;
      const source = image.currentSrc || image.src || '';
      return source.startsWith('https://') ? source : null;
    };
    const bestThumbnail = (data) => {
      const groups = [].concat(data && data.thumbnails || [], data && data.medias || []);
      for (const group of groups) {
        const images = (group && Array.isArray(group.images) ? group.images : [])
          .filter((image) => image && typeof image.url === 'string' && image.url.startsWith('https://'))
          .sort((left, right) => (left.width || 0) - (right.width || 0));
        if (images.length === 0) continue;
        const wide = images.find((image) => (image.width || 0) >= 640);
        return (wide || images[images.length - 1]).url;
      }
      return null;
    };
    let selectedCard = null;
    let selectedPath = null;
    const selectedCardNow = () => {
      if (selectedCard && selectedCard.isConnected) return selectedCard;
      const anchor = Array.from(document.querySelectorAll('a[href]')).find((candidate) => listingPath(candidate) === selectedPath);
      selectedCard = anchor ? cardRoot(anchor) : null;
      return selectedCard;
    };
    const clickPageDownload = () => {
      const button = findDownloadButton(selectedCardNow());
      if (!button) return false;
      button.click();
      return true;
    };
    window.addEventListener('click', (event) => {
      if (event.defaultPrevented || event.button !== 0) return;
      if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
      const target = event.target instanceof Element ? event.target : null;
      const anchor = target ? target.closest('a[href]') : null;
      if (!anchor) return;
      const control = target.closest('button, [role="button"], input, select, textarea, label');
      if (control && anchor.contains(control) && control !== anchor) return;
      let url;
      try {
        url = new URL(anchor.href, location.href);
      } catch (error) {
        return;
      }
      if (url.hostname !== location.hostname) return;
      const match = listingPattern.exec(url.pathname);
      if (!match) return;
      event.preventDefault();
      event.stopImmediatePropagation();
      const id = match[1];
      const card = cardRoot(anchor);
      selectedCard = card;
      selectedPath = url.pathname;
      const image = anchor.querySelector('img') || card.querySelector('img');
      const related = Array.from(card.querySelectorAll('a[href]')).filter((candidate) => listingPath(candidate) === url.pathname);
      const titles = [anchor, ...related]
        .flatMap((candidate) => [firstLine(candidate.innerText), candidate.getAttribute('title'), candidate.getAttribute('aria-label')])
        .concat(image ? [image.alt] : [])
        .map((text) => (text || '').trim())
        .filter((text) => text.length > 3);
      post({
        kind: 'listing',
        id,
        url: url.href,
        title: (titles[0] || '').slice(0, 300),
        image: imageSource(image),
        downloadable: !!findDownloadButton(card),
      });
      fetch('/i/listings/' + encodeURIComponent(id), { credentials: 'include', headers: { accept: 'application/json' } })
        .then((response) => (response.ok ? response.json() : null))
        .then((data) => {
          if (!data) return;
          post({
            kind: 'listingDetails',
            id,
            title: typeof data.title === 'string' ? data.title.slice(0, 300) : null,
            image: bestThumbnail(data),
          });
        })
        .catch((error) => console.warn('Unreal Hub cannot load the listing details', error));
    }, true);
    const panelStyle = `
:host { all: initial; }
.panel { position: fixed; top: 76px; right: 16px; bottom: 16px; width: 420px; max-width: calc(100vw - 32px); z-index: 2147483647;
  display: flex; flex-direction: column; box-sizing: border-box; border-radius: 14px; overflow: hidden;
  background: var(--background); color: var(--text); border: 1px solid var(--border);
  box-shadow: 0 24px 64px rgba(0, 0, 0, 0.45), 0 4px 16px rgba(0, 0, 0, 0.3);
  font: 14px/1.45 "Segoe UI", system-ui, sans-serif; transform: translateX(calc(100% + 32px)); opacity: 0;
  transition: transform 220ms cubic-bezier(0.2, 0.8, 0.2, 1), opacity 180ms ease; pointer-events: none; }
.panel.open { transform: none; opacity: 1; pointer-events: auto; }
.panel * { box-sizing: border-box; }
.header { display: flex; align-items: flex-start; gap: 4px; padding: 16px 12px 12px 18px; border-bottom: 1px solid var(--border); }
.title { flex: 1; min-width: 0; font-size: 16px; font-weight: 600; line-height: 1.3; overflow: hidden; display: -webkit-box; -webkit-line-clamp: 3; -webkit-box-orient: vertical; }
.icon-button { flex: none; width: 32px; height: 32px; border: 0; border-radius: 8px; background: transparent; color: var(--muted); font-size: 17px; cursor: pointer; display: grid; place-items: center; }
.icon-button:hover { background: var(--hover); color: var(--text); }
.body { flex: 1; min-height: 0; overflow-y: auto; padding: 16px 18px 18px; display: flex; flex-direction: column; gap: 14px; }
.media { width: 100%; aspect-ratio: 16 / 9; border-radius: 10px; overflow: hidden; background: var(--elevated); display: grid; place-items: center; color: var(--muted); font-size: 32px; flex: none; }
.media img { width: 100%; height: 100%; object-fit: cover; display: block; }
.badges { display: flex; flex-wrap: wrap; gap: 6px; }
.badge { padding: 2px 10px; border-radius: 999px; background: var(--elevated); color: var(--muted); font-size: 12px; }
.card { display: flex; flex-direction: column; gap: 12px; padding: 16px; border-radius: 12px; background: var(--surface); border: 1px solid var(--border); }
.heading { display: flex; align-items: center; gap: 8px; font-weight: 600; font-size: 15px; }
.check { width: 20px; height: 20px; border-radius: 50%; border: 2px solid var(--success); color: var(--success); display: grid; place-items: center; font-size: 11px; font-weight: 700; flex: none; }
.text { margin: 0; }
.muted { color: var(--muted); font-size: 13px; }
.field { display: flex; flex-direction: column; gap: 6px; }
.label { color: var(--muted); font-size: 13px; }
.select { width: 100%; height: 40px; padding: 0 12px; border-radius: 8px; border: 1px solid var(--border-strong); background: var(--input); color: var(--text); font: inherit; cursor: pointer; }
.select:focus { outline: 2px solid var(--accent); outline-offset: -1px; }
.select:disabled { color: var(--muted); cursor: default; }
.select option { background: var(--elevated); color: var(--text); }
.note { padding: 10px 12px; border-radius: 8px; font-size: 13px; white-space: pre-line; }
.note.warning { background: color-mix(in srgb, var(--warning) 12%, transparent); color: var(--warning); }
.note.error { background: color-mix(in srgb, var(--danger) 14%, transparent); color: var(--danger); }
.note.success { background: color-mix(in srgb, var(--success) 14%, transparent); color: var(--success); }
.progress { display: flex; flex-direction: column; gap: 8px; color: var(--muted); font-size: 13px; }
.track { height: 6px; border-radius: 999px; background: var(--border); overflow: hidden; }
.bar { height: 100%; border-radius: 999px; background: var(--accent); transition: width 120ms linear; }
.bar.indeterminate { width: 30%; animation: slide 1.1s ease-in-out infinite; }
@keyframes slide { from { transform: translateX(-100%); } to { transform: translateX(340%); } }
.spinner-row { display: flex; align-items: center; gap: 10px; color: var(--muted); }
.spinner { width: 16px; height: 16px; border-radius: 50%; border: 2px solid var(--border-strong); border-top-color: var(--accent); animation: spin 0.8s linear infinite; flex: none; }
@keyframes spin { to { transform: rotate(360deg); } }
.buttons { display: flex; gap: 8px; }
.button { flex: 1; height: 42px; padding: 0 14px; border-radius: 8px; border: 1px solid var(--border-strong); background: var(--elevated); color: var(--text); font: inherit; font-weight: 600; cursor: pointer; white-space: nowrap; }
.button:hover:not(:disabled) { filter: brightness(1.12); }
.button.primary { background: var(--accent); border-color: var(--accent); color: var(--accent-text); }
.button.danger { background: var(--danger); border-color: var(--danger); color: var(--accent-text); }
.button:disabled { background: var(--surface); border-color: var(--border); color: var(--muted); cursor: default; }
.footer { display: flex; align-items: center; gap: 8px; padding: 8px 12px 8px 18px; border-top: 1px solid var(--border); color: var(--muted); font-size: 12px; }
.footer .account { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.footer .button { flex: none; height: 30px; font-size: 12px; background: transparent; border-color: transparent; color: var(--text); }
.footer .button:hover:not(:disabled) { background: var(--hover); filter: none; }
`;
    let panelHost = null;
    let panel = null;
    let hideTimer = 0;
    let pendingState;
    const closingNotches = 3;
    let openListing = null;
    let scrolledNotches = 0;
    let wheelNotchSize = 0;
    const element = (tag, className, text) => {
      const node = document.createElement(tag);
      if (className) node.className = className;
      if (text !== undefined && text !== null) node.textContent = text;
      return node;
    };
    const sendAction = (action, value) => post({ kind: 'action', action, value: value === undefined || value === null ? null : String(value) });
    const ensurePanel = () => {
      if (panelHost && panelHost.isConnected) return true;
      if (!document.documentElement) return false;
      panelHost = document.createElement('unreal-hub-panel');
      const root = panelHost.attachShadow({ mode: 'closed' });
      const style = element('style', null, panelStyle);
      panel = element('aside', 'panel');
      root.append(style, panel);
      document.documentElement.appendChild(panelHost);
      return true;
    };
    const buttonElement = (spec) => {
      const node = element('button', 'button ' + spec.style, spec.label);
      node.type = 'button';
      node.disabled = !!spec.disabled;
      node.addEventListener('click', () => {
        if (spec.action === 'pageDownload') {
          sendAction(spec.action, clickPageDownload() ? 'clicked' : 'missing');
        } else {
          sendAction(spec.action, spec.value);
        }
      });
      return node;
    };
    const blockElement = (spec) => {
      switch (spec.type) {
        case 'card': {
          const node = element('section', 'card');
          spec.blocks.forEach((child) => node.appendChild(blockElement(child)));
          return node;
        }
        case 'heading': {
          const node = element('div', 'heading');
          if (spec.check) node.appendChild(element('span', 'check', '\u2713'));
          node.appendChild(element('span', null, spec.text));
          return node;
        }
        case 'text':
          return element('p', spec.muted ? 'text muted' : 'text', spec.text);
        case 'note':
          return element('div', 'note ' + spec.tone, spec.text);
        case 'select': {
          const node = element('label', 'field');
          node.appendChild(element('span', 'label', spec.label));
          const select = element('select', 'select');
          select.disabled = !!spec.disabled;
          if (spec.value === null || spec.value === undefined) {
            const placeholder = element('option', null, spec.placeholder);
            placeholder.value = '';
            placeholder.disabled = true;
            placeholder.selected = true;
            select.appendChild(placeholder);
          }
          spec.options.forEach((option) => {
            const node = element('option', null, option.label);
            node.value = option.value;
            node.selected = option.value === spec.value;
            select.appendChild(node);
          });
          select.addEventListener('change', () => sendAction(spec.id, select.value));
          node.appendChild(select);
          return node;
        }
        case 'progress': {
          const node = element('div', 'progress');
          node.appendChild(element('div', null, spec.text));
          const track = element('div', 'track');
          const known = typeof spec.fraction === 'number';
          const bar = element('div', known ? 'bar' : 'bar indeterminate');
          if (known) bar.style.width = (Math.round(spec.fraction * 1000) / 10) + '%';
          track.appendChild(bar);
          node.appendChild(track);
          return node;
        }
        case 'spinner': {
          const node = element('div', 'spinner-row');
          node.append(element('span', 'spinner'), element('span', null, spec.text));
          return node;
        }
        case 'buttons': {
          const node = element('div', 'buttons');
          spec.buttons.forEach((button) => node.appendChild(buttonElement(button)));
          return node;
        }
        default:
          return element('div');
      }
    };
    const renderPanel = (state) => {
      if (!ensurePanel()) {
        pendingState = state;
        return;
      }
      clearTimeout(hideTimer);
      if (!state) {
        openListing = null;
        scrolledNotches = 0;
        panel.classList.remove('open');
        hideTimer = setTimeout(() => panel.replaceChildren(), 260);
        return;
      }
      if (state.listingId !== openListing) {
        openListing = state.listingId;
        scrolledNotches = 0;
      }
      Object.entries(state.colors).forEach(([name, value]) => panel.style.setProperty('--' + name, value));
      const previousBody = panel.querySelector('.body');
      const scrollTop = previousBody ? previousBody.scrollTop : 0;
      const header = element('div', 'header');
      header.appendChild(element('div', 'title', state.title));
      const fullPage = element('button', 'icon-button', '\u2197');
      fullPage.type = 'button';
      fullPage.title = state.fullPageLabel;
      fullPage.addEventListener('click', () => sendAction('fullPage'));
      const close = element('button', 'icon-button', '\u2715');
      close.type = 'button';
      close.title = state.closeLabel;
      close.addEventListener('click', () => sendAction('close'));
      header.append(fullPage, close);
      const body = element('div', 'body');
      const media = element('div', 'media', state.imageUrl ? null : '\u25A6');
      if (state.imageUrl) {
        const image = element('img');
        image.src = state.imageUrl;
        image.alt = '';
        image.referrerPolicy = 'no-referrer';
        image.addEventListener('error', () => image.remove());
        media.appendChild(image);
      }
      body.appendChild(media);
      if (state.badges.length > 0) {
        const badges = element('div', 'badges');
        state.badges.forEach((badge) => badges.appendChild(element('span', 'badge', badge)));
        body.appendChild(badges);
      }
      state.blocks.forEach((block) => body.appendChild(blockElement(block)));
      const children = [header, body];
      if (state.footer) {
        const footer = element('div', 'footer');
        footer.append(element('span', 'account', state.footer.text), buttonElement(state.footer.button));
        children.push(footer);
      }
      panel.replaceChildren(...children);
      body.scrollTop = scrollTop;
      if (!panel.classList.contains('open')) {
        requestAnimationFrame(() => requestAnimationFrame(() => panel.classList.add('open')));
      }
    };
    Object.defineProperty(window, '__unrealHubRender', { value: renderPanel });
    const wheelNotches = (event) => {
      if (event.deltaMode === 1) return event.deltaY / 3;
      if (event.deltaMode === 2) return event.deltaY * closingNotches;
      const size = Math.abs(event.deltaY);
      if (size >= 50) {
        wheelNotchSize = wheelNotchSize > 0 ? Math.min(wheelNotchSize, size) : size;
        return Math.sign(event.deltaY) * Math.max(1, Math.round(size / wheelNotchSize));
      }
      return event.deltaY / 100;
    };
    window.addEventListener('wheel', (event) => {
      if (openListing === null || event.ctrlKey) return;
      if (panelHost && event.composedPath().includes(panelHost)) return;
      scrolledNotches += wheelNotches(event);
      if (Math.abs(scrolledNotches) >= closingNotches - 0.001) {
        scrolledNotches = 0;
        openListing = null;
        sendAction('close');
      }
    }, { capture: true, passive: true });
    window.addEventListener('keydown', (event) => {
      if (event.key === 'Escape' && panel && panel.classList.contains('open')) {
        event.preventDefault();
        sendAction('close');
      }
    }, true);
    const announceReady = () => {
      if (pendingState !== undefined) {
        const state = pendingState;
        pendingState = undefined;
        renderPanel(state);
      }
      post({ kind: 'ready' });
    };
    if (document.readyState === 'loading') {
      document.addEventListener('DOMContentLoaded', announceReady);
    } else {
      announceReady();
    }
  }
  if (host === 'www.epicgames.com' && location.pathname.startsWith('/id/api/redirect')) {
    const send = () => {
      const pre = document.querySelector('pre');
      const text = pre ? pre.innerText : (document.body ? document.body.innerText : '');
      post({ kind: 'authorization', body: text });
    };
    if (document.readyState === 'loading') {
      document.addEventListener('DOMContentLoaded', send);
    } else {
      send();
    }
  }
})();"#;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListingSelection {
    pub id: String,
    pub url: String,
    pub title: Option<String>,
    pub image_url: Option<String>,
    pub downloadable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BridgeMessage {
    Listing(ListingSelection),
    ListingDetails {
        id: String,
        title: Option<String>,
        image_url: Option<String>,
    },
    Authorization(String),
    Ready,
    Action {
        action: String,
        value: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Tone {
    Warning,
    Error,
    Success,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ButtonStyle {
    Primary,
    Secondary,
    Danger,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PanelButton {
    pub action: &'static str,
    pub label: String,
    pub style: ButtonStyle,
    pub disabled: bool,
    pub value: Option<String>,
}

impl PanelButton {
    pub fn new(action: &'static str, label: impl Into<String>, style: ButtonStyle) -> Self {
        Self {
            action,
            label: label.into(),
            style,
            disabled: false,
            value: None,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SelectOption {
    pub value: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum PanelBlock {
    Card {
        blocks: Vec<PanelBlock>,
    },
    Heading {
        text: String,
        check: bool,
    },
    Text {
        text: String,
        muted: bool,
    },
    Note {
        tone: Tone,
        text: String,
    },
    Select {
        id: &'static str,
        label: String,
        placeholder: String,
        value: Option<String>,
        options: Vec<SelectOption>,
        disabled: bool,
    },
    Progress {
        text: String,
        fraction: Option<f32>,
    },
    Spinner {
        text: String,
    },
    Buttons {
        buttons: Vec<PanelButton>,
    },
}

impl PanelBlock {
    pub fn note(tone: Tone, text: impl Into<String>) -> Self {
        PanelBlock::Note {
            tone,
            text: text.into(),
        }
    }

    pub fn muted(text: impl Into<String>) -> Self {
        PanelBlock::Text {
            text: text.into(),
            muted: true,
        }
    }

    pub fn spinner(text: impl Into<String>) -> Self {
        PanelBlock::Spinner { text: text.into() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PanelFooter {
    pub text: String,
    pub button: PanelButton,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelState {
    pub listing_id: String,
    pub title: String,
    pub image_url: Option<String>,
    pub badges: Vec<String>,
    pub blocks: Vec<PanelBlock>,
    pub footer: Option<PanelFooter>,
    pub close_label: String,
    pub full_page_label: String,
    pub colors: BTreeMap<&'static str, String>,
}

pub fn render_script(state: Option<&PanelState>) -> String {
    let json = state
        .and_then(|state| {
            serde_json::to_string(state)
                .map_err(|error| log::warn!("Cannot encode the Fab panel: {error}"))
                .ok()
        })
        .unwrap_or_else(|| "null".to_string());
    format!("window.__unrealHubRender && window.__unrealHubRender({json});")
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum RawMessage {
    Listing {
        id: String,
        url: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        image: Option<String>,
        #[serde(default)]
        downloadable: bool,
    },
    ListingDetails {
        id: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        image: Option<String>,
    },
    Authorization {
        body: String,
    },
    Ready,
    Action {
        action: String,
        #[serde(default)]
        value: Option<String>,
    },
}

fn split_url(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("https://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (host, path) = rest.split_at(end);
    let host = host.rsplit('@').next()?;
    let host = host.split(':').next()?;
    Some((host, path))
}

fn is_fab_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("www.fab.com") || host.eq_ignore_ascii_case("fab.com")
}

fn is_listing_id(text: &str) -> bool {
    let groups: Vec<&str> = text.split('-').collect();
    groups.len() == 5
        && groups.iter().zip([8, 4, 4, 4, 12]).all(|(group, length)| {
            group.len() == length && group.chars().all(|character| character.is_ascii_hexdigit())
        })
}

pub fn listing_id_from_url(url: &str) -> Option<String> {
    let (host, path) = split_url(url.trim())?;
    if !is_fab_host(host) {
        return None;
    }
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let mut segments = path.split('/').filter(|segment| !segment.is_empty());
    segments.find(|segment| *segment == "listings")?;
    let id = segments.next()?;
    is_listing_id(id).then(|| id.to_ascii_lowercase())
}

fn non_empty(text: Option<String>) -> Option<String> {
    text.map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

fn https_only(url: Option<String>) -> Option<String> {
    non_empty(url).filter(|url| url.starts_with("https://"))
}

pub fn parse_message(source: &str, body: &str) -> Option<BridgeMessage> {
    let (host, path) = split_url(source)?;
    match serde_json::from_str::<RawMessage>(body).ok()? {
        RawMessage::Listing {
            id,
            url,
            title,
            image,
            downloadable,
        } => {
            if !is_fab_host(host) {
                return None;
            }
            let id = listing_id_from_url(&url).filter(|parsed| parsed.eq_ignore_ascii_case(&id))?;
            Some(BridgeMessage::Listing(ListingSelection {
                id,
                url,
                title: non_empty(title),
                image_url: https_only(image),
                downloadable,
            }))
        }
        RawMessage::ListingDetails { id, title, image } => {
            if !is_fab_host(host) || !is_listing_id(&id) {
                return None;
            }
            Some(BridgeMessage::ListingDetails {
                id: id.to_ascii_lowercase(),
                title: non_empty(title),
                image_url: https_only(image),
            })
        }
        RawMessage::Authorization { body } => {
            let trusted = host.eq_ignore_ascii_case("www.epicgames.com")
                && path.starts_with("/id/api/redirect");
            trusted.then_some(BridgeMessage::Authorization(body))
        }
        RawMessage::Ready => is_fab_host(host).then_some(BridgeMessage::Ready),
        RawMessage::Action { action, value } => {
            is_fab_host(host).then_some(BridgeMessage::Action { action, value })
        }
    }
}

pub fn authorization_payload(page_text: &str) -> &str {
    page_text
        .find('{')
        .zip(page_text.rfind('}'))
        .and_then(|(start, end)| page_text.get(start..=end))
        .unwrap_or(page_text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTING: &str = "0d1f8f5b-6a7c-4e3d-9b2a-1c2d3e4f5a6b";

    #[test]
    fn extracts_listing_ids_from_fab_urls() {
        assert_eq!(
            listing_id_from_url(&format!("https://www.fab.com/listings/{LISTING}")).as_deref(),
            Some(LISTING)
        );
        assert_eq!(
            listing_id_from_url(&format!(
                "https://www.fab.com/ko/listings/{}?tab=reviews#top",
                LISTING.to_uppercase()
            ))
            .as_deref(),
            Some(LISTING)
        );
        assert_eq!(
            listing_id_from_url("https://www.fab.com/listings/not-a-uuid"),
            None
        );
        assert_eq!(
            listing_id_from_url(&format!("https://evil.example/listings/{LISTING}")),
            None
        );
        assert_eq!(
            listing_id_from_url(&format!("http://www.fab.com/listings/{LISTING}")),
            None
        );
        assert_eq!(
            listing_id_from_url("https://www.fab.com/search?q=rock"),
            None
        );
    }

    #[test]
    fn accepts_listing_clicks_only_from_fab() {
        let body = format!(
            r#"{{"kind":"listing","id":"{LISTING}","url":"https://www.fab.com/listings/{LISTING}","title":"  Stone Crusher  ","image":"https://media.fab.com/a.jpg"}}"#
        );
        assert_eq!(
            parse_message("https://www.fab.com/category/3d", &body),
            Some(BridgeMessage::Listing(ListingSelection {
                id: LISTING.into(),
                url: format!("https://www.fab.com/listings/{LISTING}"),
                title: Some("Stone Crusher".into()),
                image_url: Some("https://media.fab.com/a.jpg".into()),
                downloadable: false,
            }))
        );
        assert_eq!(
            parse_message("https://www.epicgames.com/store", &body),
            None
        );
        let mismatched = body.replace(
            &format!(r#""id":"{LISTING}""#),
            r#""id":"11111111-2222-3333-4444-555555555555""#,
        );
        assert_eq!(parse_message("https://www.fab.com/", &mismatched), None);
    }

    #[test]
    fn accepts_authorization_only_from_the_epic_redirect_page() {
        let body = r#"{"kind":"authorization","body":"{\"authorizationCode\":\"x\"}"}"#;
        assert_eq!(
            parse_message(
                "https://www.epicgames.com/id/api/redirect?clientId=abc&responseType=code",
                body
            ),
            Some(BridgeMessage::Authorization(
                r#"{"authorizationCode":"x"}"#.into()
            ))
        );
        assert_eq!(
            parse_message("https://www.fab.com/id/api/redirect", body),
            None
        );
        assert_eq!(
            parse_message(
                "https://www.epicgames.com.evil.example/id/api/redirect",
                body
            ),
            None
        );
        assert_eq!(
            parse_message(
                "https://www.epicgames.com@evil.example/id/api/redirect",
                body
            ),
            None
        );
        assert_eq!(parse_message("https://www.epicgames.com/store", body), None);
        assert_eq!(
            parse_message("https://www.epicgames.com/id/api/redirect", "nope"),
            None
        );
    }

    #[test]
    fn trims_viewer_text_around_the_authorization_json() {
        assert_eq!(
            authorization_payload("Pretty-print\n{\"authorizationCode\":\"abc\"}\n"),
            r#"{"authorizationCode":"abc"}"#
        );
        assert_eq!(authorization_payload("plain"), "plain");
    }

    #[test]
    fn accepts_panel_messages_only_from_fab() {
        assert_eq!(
            parse_message("https://www.fab.com/", r#"{"kind":"ready"}"#),
            Some(BridgeMessage::Ready)
        );
        assert_eq!(
            parse_message(
                "https://www.fab.com/",
                r#"{"kind":"action","action":"version","value":"2"}"#
            ),
            Some(BridgeMessage::Action {
                action: "version".into(),
                value: Some("2".into())
            })
        );
        assert_eq!(
            parse_message(
                "https://www.epicgames.com/",
                r#"{"kind":"action","action":"export"}"#
            ),
            None
        );
    }

    #[test]
    fn renders_panel_state_as_a_script_call() {
        assert_eq!(
            render_script(None),
            "window.__unrealHubRender && window.__unrealHubRender(null);"
        );
        let state = PanelState {
            listing_id: LISTING.into(),
            title: "Rock </script>".into(),
            image_url: None,
            badges: vec!["3D".into()],
            blocks: vec![PanelBlock::Buttons {
                buttons: vec![PanelButton::new("export", "Export", ButtonStyle::Primary)],
            }],
            footer: None,
            close_label: "Close".into(),
            full_page_label: "Open".into(),
            colors: BTreeMap::from([("accent", "hsla(210, 70%, 50%, 1)".into())]),
        };
        let script = render_script(Some(&state));
        let json = script
            .strip_prefix("window.__unrealHubRender && window.__unrealHubRender(")
            .and_then(|rest| rest.strip_suffix(");"))
            .unwrap();
        let value: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(value["title"], "Rock </script>");
        assert_eq!(value["listingId"], LISTING);
        assert_eq!(value["colors"]["accent"], "hsla(210, 70%, 50%, 1)");
        assert_eq!(value["blocks"][0]["type"], "buttons");
        assert_eq!(value["blocks"][0]["buttons"][0]["style"], "primary");
    }

    #[test]
    fn accepts_listing_details_only_from_fab() {
        let body = format!(
            r#"{{"kind":"listingDetails","id":"{}","title":"Rock","image":"http://media.fab.com/a.jpg"}}"#,
            LISTING.to_uppercase()
        );
        assert_eq!(
            parse_message("https://www.fab.com/library", &body),
            Some(BridgeMessage::ListingDetails {
                id: LISTING.into(),
                title: Some("Rock".into()),
                image_url: None,
            })
        );
        assert_eq!(parse_message("https://www.epicgames.com/", &body), None);
        assert_eq!(
            parse_message(
                "https://www.fab.com/",
                r#"{"kind":"listingDetails","id":"../../etc"}"#
            ),
            None
        );
    }
}
