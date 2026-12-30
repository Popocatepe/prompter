package ro.cursurioffline.app

/** Citește lecția afișată deja pe ecran: titlu, text ca Markdown, linkuri și fișiere. Nu navighează și nu apasă nimic. */
object PageReader {
    const val SCRIPT = """
(() => {
  const root = document.querySelector('main, [role=main], article') || document.body;
  const SKIP = 'script,style,noscript,template,nav,header,footer,aside,button,input,select,textarea,svg,video,audio,dialog,[hidden],[aria-hidden=true]';
  const DOC = /\.(pdf|docx?|xlsx?|pptx?|csv|txt|rtf|epub|zip|rar|7z|mp3|m4a|wav|psd|ai|fig|json)$/i;
  const h = root.querySelector('h1') || document.querySelector('h1');
  const files = new Map();
  const abs = u => { try { const x = new URL(u, location.href); return x.protocol === 'https:' || x.protocol === 'http:' ? x.href : ''; } catch (e) { return ''; } };
  const isDoc = u => { try { return DOC.test(new URL(u).pathname); } catch (e) { return false; } };
  const esc = s => s.replace(/[\\`*_\[\]<>#]/g, '\\${'$'}&');
  const dest = u => '<' + u.replace(/[<>\s]/g, encodeURIComponent) + '>';
  const kids = (n, pre) => [...n.childNodes].map(c => walk(c, pre)).join('');
  const walk = (n, pre) => {
    if (n.nodeType === 3) return pre ? n.data : esc(n.data.replace(/\s+/g, ' '));
    if (n.nodeType !== 1 || n === h || n.matches(SKIP)) return '';
    const t = n.tagName;
    if (/^H[1-6]${'$'}/.test(t)) return '\n\n' + '#'.repeat(+t[1]) + ' ' + kids(n).replace(/\s+/g, ' ').trim() + '\n\n';
    if (t === 'BR') return '\\\n';
    if (t === 'HR') return '\n\n---\n\n';
    if (t === 'PRE') return '\n\n~~~~\n' + n.textContent.replace(/~~~~/g, '~~~') + '\n~~~~\n\n';
    if (t === 'IMG') { const u = abs(n.currentSrc || n.src); return u.startsWith('https:') && n.naturalWidth > 48 ? '![' + esc(n.alt || '') + '](' + dest(u) + ')' : ''; }
    if (t === 'IFRAME' || t === 'EMBED' || t === 'OBJECT') {
      const u = abs(n.src || n.data || '');
      if (!u) return '';
      if (isDoc(u)) { files.set(u, ''); return ''; }
      return /youtube|youtu\.be|loom|vimeo|wistia|docs\.google|drive\.google/.test(u) ? '\n\n[' + esc(n.title || 'Conținut extern') + '](' + dest(u) + ')\n\n' : '';
    }
    if (t === 'A') {
      const u = abs(n.getAttribute('href') || ''), text = kids(n).replace(/\s+/g, ' ').trim();
      if (!u) return text;
      if (n.hasAttribute('download') || isDoc(u)) files.set(u, n.getAttribute('download') || '');
      return '[' + (text || esc(u)) + '](' + dest(u) + ')';
    }
    if (t === 'LI') {
      const mark = n.parentElement && n.parentElement.tagName === 'OL' ? [...n.parentElement.children].indexOf(n) + 1 + '. ' : '- ';
      return '\n' + mark + kids(n).trim().replace(/\n+/g, '\n' + ' '.repeat(mark.length));
    }
    if (t === 'BLOCKQUOTE') return '\n\n> ' + kids(n).trim().replace(/\n/g, '\n> ') + '\n\n';
    if (t === 'STRONG' || t === 'B') { const s = kids(n).trim(); return s ? ' **' + s + '** ' : ''; }
    const s = kids(n);
    return /^(P|DIV|SECTION|ARTICLE|MAIN|UL|OL|TABLE|TR|FIGURE)${'$'}/.test(t) ? '\n\n' + s + '\n\n' : t === 'TD' || t === 'TH' ? s + ' ' : s;
  };
  const title = ((h && h.innerText) || document.title.split(' | ')[0] || '').trim();
  const markdown = walk(root).replace(/[ \t]+\n/g, '\n').replace(/\n{3,}/g, '\n\n').trim();
  return JSON.stringify({ title, markdown, files: [...files].map(([url, name]) => ({ url, name })) });
})()
"""
}
