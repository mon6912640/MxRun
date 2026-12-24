import { useEffect, useState } from 'react'
import type { KeyboardEvent as ReactKeyboardEvent } from 'react'
import {
  ArrowRight,
  ArrowUpRight,
  Calculator,
  Check,
  ChevronRight,
  Download,
  FolderSearch,
  Github,
  Grid2X2,
  Keyboard,
  Menu,
  PackageOpen,
  ScanSearch,
  Search,
  Settings2,
  X,
  Zap,
} from 'lucide-react'
import '../App.css'

const LINKS = {
  release: 'https://github.com/mon6912640/MxRun/releases/latest',
  repo: 'https://github.com/mon6912640/MxRun',
  guide: 'https://github.com/mon6912640/MxRun/blob/master/docs/%E4%BD%BF%E7%94%A8%E6%8C%87%E5%8D%97.md',
  changelog: 'https://github.com/mon6912640/MxRun/releases',
  license: 'https://github.com/mon6912640/MxRun/blob/master/LICENSE',
  everything: 'https://www.voidtools.com/zh-cn/downloads/',
  anything: 'https://github.com/mon6912640/anything/releases/latest',
}

const showcases = [
  {
    id: 'launcher',
    label: '启动应用',
    icon: Search,
    title: '名字、拼音、首字母，随你怎么记',
    description: '不用整理应用清单，也不必离开键盘。输入 jsb 联想记事本，按数字或回车直接启动。',
    image: './images/launcher.png',
    alt: 'MxRun 深色主界面，搜索框提示可按数字启动，下方列出带序号的常用应用',
    width: 680,
    height: 400,
    points: ['拼音、首字母与关键词联想', '按数字选行，像选词一样顺手', '带参数快捷项自动记住历史输入'],
  },
  {
    id: 'files',
    label: '文件搜索',
    icon: FolderSearch,
    title: '@ 一敲，文件就在眼前',
    description: '借助 Everything 或 anything 的本地索引，在同一个输入框里找到文件和目录。',
    image: './images/files.png',
    alt: 'MxRun 文件搜索界面，在 @ 模式下检索设计相关文件与文件夹',
    width: 680,
    height: 882,
    points: ['Enter 打开，Ctrl+Enter 定位', 'Ctrl+C 复制完整路径', 'Ctrl+S 转为快捷项（弹卡片确认）'],
  },
  {
    id: 'manager',
    label: '快捷项管理',
    icon: Grid2X2,
    title: '常用内容，不再散落各处',
    description: '应用、目录、网址和命令都能收进同一个清单，维护时也不会丢掉启动记录。',
    image: './images/manager.png',
    alt: 'MxRun 快捷项管理界面，可按来源、失效状态和最近删除筛选',
    width: 860,
    height: 510,
    points: ['F2 编辑，Insert 新建', '失效路径修复与最近删除恢复', '按来源筛选，删除后不被重新扫描带回'],
  },
  {
    id: 'shortcuts',
    label: '快捷键速查',
    icon: Keyboard,
    title: '按键不用背，按 ? 一屏看全',
    description: '数字选行、常用按键、搜索与文件快捷键都整理在一页。看完按 Esc 回到刚才的搜索，输入的词还在。',
    image: './images/shortcuts.png',
    alt: 'MxRun 内置快捷键速查页，分四组列出常用按键与作用',
    width: 800,
    height: 410,
    points: ['右上角 ? 图标一键打开', '设置侧边栏与托盘菜单也能直达', '内置静态速查表，即开即看不联网'],
  },
  {
    id: 'settings',
    label: '个性设置',
    icon: Settings2,
    title: '现代外观，也保留你的习惯',
    description: '热键、主题、自动发现和文件索引都可调整。便携目录换一个位置，集成路径也能自动修正。',
    image: './images/settings.png',
    alt: 'MxRun 浅色常规设置界面，可修改热键、开机自启和自动发现',
    width: 800,
    height: 410,
    points: ['明暗主题跟随系统或手动切换', '自定义呼出热键与后台发现', 'portable.txt 让数据随目录迁移'],
  },
]

export default function Home() {
  const [menuOpen, setMenuOpen] = useState(false)
  const [activeId, setActiveId] = useState(showcases[0].id)
  const active = showcases.find((item) => item.id === activeId) ?? showcases[0]

  useEffect(() => {
    if (!menuOpen) return
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setMenuOpen(false)
    }
    window.addEventListener('keydown', closeOnEscape)
    return () => window.removeEventListener('keydown', closeOnEscape)
  }, [menuOpen])

  const closeMenu = () => setMenuOpen(false)

  const handleTabKeyDown = (event: ReactKeyboardEvent<HTMLButtonElement>, index: number) => {
    let nextIndex: number | undefined
    if (event.key === 'ArrowRight') nextIndex = (index + 1) % showcases.length
    if (event.key === 'ArrowLeft') nextIndex = (index - 1 + showcases.length) % showcases.length
    if (event.key === 'Home') nextIndex = 0
    if (event.key === 'End') nextIndex = showcases.length - 1
    if (nextIndex === undefined) return

    event.preventDefault()
    const nextId = showcases[nextIndex].id
    setActiveId(nextId)
    document.getElementById(`showcase-tab-${nextId}`)?.focus()
  }

  return (
    <div className="site" id="top">
      <a className="skip-link" href="#main">跳到主要内容</a>

      <header className="site-header">
        <div className="nav-shell">
          <a className="brand" href="#top" aria-label="MxRun 首页" onClick={closeMenu}>
            <img src="./mxrun.png" width="40" height="40" alt="" />
            <span>MxRun</span>
          </a>

          <nav
            className={`main-nav${menuOpen ? ' is-open' : ''}`}
            id="main-navigation"
            aria-label="主导航"
          >
            <a href="#features" onClick={closeMenu}>功能</a>
            <a href="#showcase" onClick={closeMenu}>界面</a>
            <a href="#quickstart" onClick={closeMenu}>快速上手</a>
            <a href={LINKS.repo} target="_blank" rel="noreferrer" onClick={closeMenu}>
              <Github size={15} aria-hidden="true" /> GitHub <ArrowUpRight size={14} aria-hidden="true" />
            </a>
            <a className="mobile-download" href={LINKS.release} target="_blank" rel="noreferrer" onClick={closeMenu}>
              下载便携版 <Download size={16} aria-hidden="true" />
            </a>
          </nav>

          <div className="nav-actions">
            <a className="nav-download" href={LINKS.release} target="_blank" rel="noreferrer">
              下载 <ArrowUpRight size={15} aria-hidden="true" />
            </a>
            <button
              className="menu-button"
              type="button"
              aria-label={menuOpen ? '关闭导航菜单' : '打开导航菜单'}
              aria-expanded={menuOpen}
              aria-controls="main-navigation"
              onClick={() => setMenuOpen((open) => !open)}
            >
              {menuOpen ? <X aria-hidden="true" /> : <Menu aria-hidden="true" />}
            </button>
          </div>
        </div>
      </header>

      <main id="main">
        <section className="hero section-shell" aria-labelledby="hero-title">
          <div className="hero-copy">
            <div className="status-pill">
              <span className="status-dot" aria-hidden="true" />
              Windows x64 · 免费开源 · 便携可用
            </div>
            <h1 id="hero-title">
              打开软件，<br />
              <span>就像打出一个词。</span>
            </h1>
            <p className="hero-lead">
              用输入法的节奏打开目标：热键随手呼出，拼音首字母联想候选，按数字选行启动——手不用离开键盘。
              Windows 键盘启动器：拼音开应用，按 @ 找文件，按 = 做计算。
            </p>
            <div className="hero-actions">
              <a className="button button-primary" href={LINKS.release} target="_blank" rel="noreferrer">
                <Download size={19} aria-hidden="true" />
                下载 Windows 便携版
                <ArrowUpRight size={17} aria-hidden="true" />
              </a>
              <a className="text-link" href="#showcase">
                看看怎么用 <ChevronRight size={17} aria-hidden="true" />
              </a>
            </div>
            <div className="hero-notes" aria-label="产品特点">
              <span><Check size={15} aria-hidden="true" />无需安装</span>
              <span><Check size={15} aria-hidden="true" />数据可便携</span>
              <span><Check size={15} aria-hidden="true" />MIT 许可</span>
            </div>
          </div>

          <div className="hero-visual">
            <div className="hotkey-hint" aria-label="默认呼出热键 Alt 加 F1">
              <kbd>Alt</kbd><span>+</span><kbd>F1</kbd>
            </div>
            <figure className="hero-shot">
              <img
                src="./images/launcher.png"
                width="680"
                height="400"
                alt="MxRun 深色主界面，展示搜索提示、常用应用图标与数字序号"
                fetchPriority="high"
              />
            </figure>
            <div className="hero-caption" aria-label="像输入法选词：输入 jsb 联想记事本，按数字 1 启动">
              <span className="caption-key">jsb</span>
              <ArrowRight size={17} aria-hidden="true" />
              <span>记事本</span>
              <kbd>1</kbd>
            </div>
          </div>
        </section>

        <div className="mode-strip section-shell" aria-label="一个输入框的三种用法">
          <div><Search size={20} aria-hidden="true" /><strong>拼音</strong><span>启动应用</span></div>
          <div><FolderSearch size={20} aria-hidden="true" /><strong>@</strong><span>搜索文件</span></div>
          <div><Calculator size={20} aria-hidden="true" /><strong>=</strong><span>即时计算</span></div>
          <div><Keyboard size={20} aria-hidden="true" /><strong>Alt+F1</strong><span>随时呼出</span></div>
        </div>

        <section className="ime-section section-shell" id="ime" aria-labelledby="ime-title">
          <div className="section-heading">
            <p className="section-label">像输入法一样</p>
            <h2 id="ime-title">会打字，就会打开软件</h2>
            <p>不记鼠标点哪里，也不学复杂命令。MxRun 把打开目标变成一次熟悉的打字动作：切出来、敲首字母、选候选。</p>
          </div>

          <div className="ime-grid">
            <article>
              <kbd>Alt+F1</kbd>
              <h3>随手呼出</h3>
              <p>像切换中英文一样随时叫出来，执行完自动收起，不打断手头的事。</p>
            </article>
            <article>
              <kbd>jsb</kbd>
              <h3>拼音联想</h3>
              <p>首字母、全拼、自定义短词都能敲。候选边打边出，记得不全也能找到。</p>
            </article>
            <article>
              <kbd>1</kbd>
              <h3>数字选词</h3>
              <p>空框按数字直接开；打字时数字不改变结果就执行对应行，像按数字选词上屏。</p>
            </article>
            <article>
              <kbd>词频</kbd>
              <h3>越用越懂你</h3>
              <p>按使用频率和最近使用排序，还能给常用项设专属关键字、记住参数输入历史。</p>
            </article>
          </div>
          <p className="ime-note">输入时若数字改变了匹配结果则继续搜索；需要精确指定某一行，可输入 # 加序号（如 b#3）。</p>
        </section>

        <section className="features section-shell" id="features" aria-labelledby="features-title">
          <div className="section-heading">
            <p className="section-label">为键盘流而生</p>
            <h2 id="features-title">只保留让启动更快的事</h2>
            <p>不是把功能堆进启动器，而是让搜索、执行和维护都顺着同一个动作自然完成。</p>
          </div>

          <div className="feature-layout">
            <article className="feature-main">
              <div className="feature-icon"><Keyboard aria-hidden="true" /></div>
              <p className="feature-number">01 / 搜索</p>
              <h3>记得不全，也能准确找到</h3>
              <p>名称、关键词、全拼和拼音首字母都能搜，联想候选像输入法一样顺手。短查询优先词首匹配，长查询再模糊匹配，减少无关结果。</p>
              <div className="query-demo" aria-label="输入 jsb 找到记事本">
                <span className="query-input">jsb<span className="query-caret" aria-hidden="true" /></span>
                <ArrowRight aria-hidden="true" />
                <span className="query-result"><img src="./mxrun.png" alt="" width="28" height="28" />记事本<kbd>1</kbd></span>
              </div>
            </article>

            <div className="feature-side">
              <article>
                <div className="feature-icon"><Zap aria-hidden="true" /></div>
                <p className="feature-number">02 / 性能</p>
                <h3>慢工作，放到后台</h3>
                <p>应用发现采用增量扫描，图标按需加载。首帧先出现，后台再补齐，不让数据准备阻塞呼出。</p>
              </article>
              <article>
                <div className="feature-icon"><PackageOpen aria-hidden="true" /></div>
                <p className="feature-number">03 / 便携</p>
              <h3>整个目录，就是你的配置</h3>
                <p>快捷项、历史和设置保存在便携目录。升级时保留 data 文件夹，替换程序即可继续。</p>
              </article>
            </div>
          </div>

          <div className="discovery-note">
            <ScanSearch aria-hidden="true" />
            <div>
              <strong>新装的应用，会自己出现</strong>
              <span>自动发现开始菜单和商店应用，按真实路径去重；你删过的快捷项不会被后台扫描重新带回。</span>
            </div>
          </div>
        </section>

        <section className="showcase-section" id="showcase" aria-labelledby="showcase-title">
          <div className="section-shell">
            <div className="section-heading section-heading-dark">
              <p className="section-label">真实界面，不是概念图</p>
              <h2 id="showcase-title">一个窗口，五种工作状态</h2>
              <p>切换下面的视图，看看启动、文件搜索、管理、速查和设置如何保持一致。</p>
            </div>

            <div className="showcase-tabs" role="tablist" aria-label="选择要查看的 MxRun 界面">
              {showcases.map((item, index) => (
                <button
                  key={item.id}
                  id={`showcase-tab-${item.id}`}
                  type="button"
                  role="tab"
                  aria-selected={activeId === item.id}
                  aria-controls="showcase-panel"
                  tabIndex={activeId === item.id ? 0 : -1}
                  className={activeId === item.id ? 'is-active' : ''}
                  onClick={() => setActiveId(item.id)}
                  onKeyDown={(event) => handleTabKeyDown(event, index)}
                >
                  <item.icon size={17} aria-hidden="true" />
                  {item.label}
                </button>
              ))}
            </div>

            <div
              className="showcase-stage"
              id="showcase-panel"
              role="tabpanel"
              aria-labelledby={`showcase-tab-${active.id}`}
              key={active.id}
            >
              <div className="showcase-copy">
                <p className="showcase-mode">{active.label}</p>
                <h3>{active.title}</h3>
                <p>{active.description}</p>
                <ul>
                  {active.points.map((point) => (
                    <li key={point}><Check size={17} aria-hidden="true" />{point}</li>
                  ))}
                </ul>
                {active.id === 'files' && (
                  <p className="showcase-requirement">
                    需要配合 <a href={LINKS.everything} target="_blank" rel="noreferrer">Everything</a> 或 <a href={LINKS.anything} target="_blank" rel="noreferrer">anything</a> 使用。
                  </p>
                )}
              </div>
              <figure className={`showcase-figure${active.id === 'files' ? ' is-portrait' : ''}`}>
                <img
                  src={active.image}
                  width={active.width}
                  height={active.height}
                  alt={active.alt}
                  loading="lazy"
                />
              </figure>
            </div>
          </div>
        </section>

        <section className="quickstart section-shell" id="quickstart" aria-labelledby="quickstart-title">
          <div className="section-heading">
            <p className="section-label">第一次使用</p>
            <h2 id="quickstart-title">三步，把鼠标动作交给键盘</h2>
            <p>从下载到第一次启动，不需要安装向导，也不需要先配置一堆选项。</p>
          </div>

          <ol className="steps">
            <li>
              <span className="step-number">1</span>
              <div>
                <h3>下载并解压</h3>
                <p>在发布页取得以 <code>-portable.zip</code> 结尾的压缩包，解压到固定目录。</p>
                <a href={LINKS.release} target="_blank" rel="noreferrer">打开发布页 <ArrowUpRight size={15} aria-hidden="true" /></a>
              </div>
            </li>
            <li>
              <span className="step-number">2</span>
              <div>
                <h3>运行 mxrun.exe</h3>
                <p>程序会驻留托盘并自动发现应用。想从资源管理器加项，可在设置中开启右键菜单。</p>
              </div>
            </li>
            <li>
              <span className="step-number">3</span>
              <div>
                <h3><kbd>Alt</kbd> + <kbd>F1</kbd>，开始打字</h3>
                <p>空框直接按数字就能启动常用行；也可以试试 <code>jsb</code> 找记事本、<code>@设计</code> 找文件，或者 <code>=128*36</code> 得到 4608。</p>
                <a href={LINKS.guide} target="_blank" rel="noreferrer">阅读完整使用指南 <ArrowUpRight size={15} aria-hidden="true" /></a>
              </div>
            </li>
          </ol>
        </section>

        <section className="download-section section-shell" aria-labelledby="download-title">
          <div className="download-mark">
            <img src="./mxrun.png" width="72" height="72" alt="" />
          </div>
          <div className="download-copy">
            <p className="section-label">MxRun for Windows</p>
            <h2 id="download-title">让常用应用，离键盘更近。</h2>
            <p>免费、开源、无需安装。保留你的快捷项和使用习惯，其余交给 MxRun。</p>
          </div>
          <a className="button button-primary" href={LINKS.release} target="_blank" rel="noreferrer">
            <Download size={19} aria-hidden="true" />
            前往下载
            <ArrowUpRight size={17} aria-hidden="true" />
          </a>
        </section>
      </main>

      <footer className="site-footer">
        <div className="section-shell footer-inner">
          <div className="footer-brand">
            <img src="./mxrun.png" width="32" height="32" alt="" />
            <div><strong>MxRun</strong><span>Windows 键盘启动器</span></div>
          </div>
          <nav aria-label="页脚导航">
            <a href={LINKS.repo} target="_blank" rel="noreferrer">GitHub</a>
            <a href={LINKS.guide} target="_blank" rel="noreferrer">使用指南</a>
            <a href={LINKS.changelog} target="_blank" rel="noreferrer">更新日志</a>
            <a href={LINKS.license} target="_blank" rel="noreferrer">MIT 许可</a>
          </nav>
          <p>© {new Date().getFullYear()} MxRun · Rust + egui</p>
        </div>
      </footer>
    </div>
  )
}
