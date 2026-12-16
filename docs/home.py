"""Texts of the landing page and of the header, one entry per language.

The terminal block is real output of the commands it shows, run with a busybox image named
`alpine`; update it when the CLI output changes.
"""

NAV = {
    "en": {"docs": "Docs", "arch": "Architecture", "bench": "Benchmarks", "compat": "Docker Compatibility", "install": "Install Docs"},
    "pt": {"docs": "Docs", "arch": "Arquitetura", "bench": "Benchmarks", "compat": "Compatibilidade Docker", "install": "Instalação"},
    "es": {"docs": "Docs", "arch": "Arquitectura", "bench": "Benchmarks", "compat": "Compatibilidad Docker", "install": "Instalación"},
    "zh": {"docs": "文档", "arch": "架构", "bench": "性能测试", "compat": "Docker 兼容性", "install": "安装说明"},
}

HOME = {
    "en": {
        "title": "Native Linux containers on Windows",
        "badge": "Native Linux Runtime — No VM, no CPU emulation",
        "h1": "Native Linux Containers<br>on Windows. Zero VM.",
        "lead": "Run unmodified Linux x86-64 ELF binaries directly on Windows with Rust. "
                "No WSL, no virtualization: direct CPU execution, syscall translation and isolation in a less privileged AppContainer.",
        "cargo": "Install with Cargo:",
        "read": "Read the Docs",
        "copy": "Copy",
        "cards": [
            ("Native Syscall Translation",
             "Intercepts x86-64 Linux system calls with int3 and vectored exception handling and translates them "
             "to Windows. Simulates mmap, /proc, fork, signals and Linux file permissions."),
            ("AppContainer &amp; Job Objects",
             "Lightweight isolation without a hypervisor. Windows AppContainers and Job Objects apply CPU, memory, "
             "process, network and volume limits."),
            ("Docker &amp; Compose Compatible",
             "The familiar workflow: run, exec, ps, logs, build, networks, volumes and compose up, following "
             "Docker's behavior for existing Linux images."),
        ],
        "facts": ["Written in Rust", "Native x86-64 execution", "No Hyper-V / WSL required"],
    },
    "pt": {
        "title": "Contêineres Linux nativos no Windows",
        "badge": "Runtime Linux nativo — sem VM, sem emulação de CPU",
        "h1": "Contêineres Linux nativos<br>no Windows. Zero VM.",
        "lead": "Execute binários ELF Linux x86-64 sem modificações direto no Windows, com Rust. "
                "Sem WSL e sem virtualização: execução direta na CPU, tradução de syscalls e isolamento em AppContainer menos privilegiado.",
        "cargo": "Instale com o Cargo:",
        "read": "Ler a documentação",
        "copy": "Copiar",
        "cards": [
            ("Tradução nativa de syscalls",
             "Intercepta as chamadas de sistema Linux x86-64 com int3 e tratamento vetorizado de exceções e as "
             "traduz para o Windows. Simula mmap, /proc, fork, sinais e permissões de arquivo do Linux."),
            ("AppContainer e Job Objects",
             "Isolamento leve, sem hipervisor. AppContainers e Job Objects do Windows aplicam os limites de CPU, "
             "memória, processos, rede e volumes."),
            ("Compatível com Docker e Compose",
             "O fluxo que você já conhece: run, exec, ps, logs, build, redes, volumes e compose up, seguindo o "
             "comportamento do Docker com imagens Linux existentes."),
        ],
        "facts": ["Escrito em Rust", "Execução x86-64 nativa", "Sem Hyper-V nem WSL"],
    },
    "es": {
        "title": "Contenedores Linux nativos en Windows",
        "badge": "Runtime Linux nativo — sin VM, sin emulación de CPU",
        "h1": "Contenedores Linux nativos<br>en Windows. Cero VM.",
        "lead": "Ejecute binarios ELF Linux x86-64 sin modificaciones directamente en Windows, con Rust. "
                "Sin WSL ni virtualización: ejecución directa en la CPU, traducción de syscalls y aislamiento en un AppContainer con menos privilegios.",
        "cargo": "Instale con Cargo:",
        "read": "Leer la documentación",
        "copy": "Copiar",
        "cards": [
            ("Traducción nativa de syscalls",
             "Intercepta las llamadas al sistema Linux x86-64 con int3 y manejo vectorizado de excepciones y las "
             "traduce a Windows. Simula mmap, /proc, fork, señales y permisos de archivo de Linux."),
            ("AppContainer y Job Objects",
             "Aislamiento ligero, sin hipervisor. Los AppContainers y Job Objects de Windows aplican los límites de "
             "CPU, memoria, procesos, red y volúmenes."),
            ("Compatible con Docker y Compose",
             "El flujo de siempre: run, exec, ps, logs, build, redes, volúmenes y compose up, siguiendo el "
             "comportamiento de Docker con imágenes Linux existentes."),
        ],
        "facts": ["Escrito en Rust", "Ejecución x86-64 nativa", "Sin Hyper-V ni WSL"],
    },
    "zh": {
        "title": "Windows 上的原生 Linux 容器",
        "badge": "原生 Linux 运行时——无虚拟机，无 CPU 模拟",
        "h1": "Windows 上的原生<br>Linux 容器。零虚拟机。",
        "lead": "用 Rust 直接在 Windows 上运行未经修改的 Linux x86-64 ELF 二进制文件。"
                "无需 WSL，无需虚拟化：CPU 直接执行、系统调用转换和低特权 AppContainer 隔离。",
        "cargo": "用 Cargo 安装：",
        "read": "阅读文档",
        "copy": "复制",
        "cards": [
            ("原生系统调用转换",
             "用 int3 和向量化异常处理拦截 x86-64 Linux 系统调用，并转换到 Windows。"
             "模拟 mmap、/proc、fork、信号和 Linux 文件权限。"),
            ("AppContainer 与 Job Object",
             "无需虚拟机监控程序的轻量隔离。Windows 的 AppContainer 和 Job Object 负责 CPU、内存、进程、网络和卷的限制。"),
            ("兼容 Docker 与 Compose",
             "熟悉的用法：run、exec、ps、logs、build、网络、卷和 compose up，对现有 Linux 镜像遵循 Docker 的行为。"),
        ],
        "facts": ["使用 Rust 编写", "x86-64 原生执行", "无需 Hyper-V / WSL"],
    },
}

TERMINAL = r"""<b>PS C:\&gt;</b> elfo run --rm alpine uname -a
Linux d3f7b2f9fa0b 6.1.0-elfo #1 elfo x86_64 Linux

<b>PS C:\&gt;</b> elfo compose up -d
Network shop_default  <i>Created</i>
Container shop-api-1  <i>Started</i>
Container shop-cache-1  <i>Started</i>

<b>PS C:\&gt;</b> elfo ps --format '{{.Names}}  {{.Image}}  {{.Ports}}'
shop-api-1  alpine  0.0.0.0:8080-&gt;8080/tcp
shop-cache-1  alpine"""

LOGO = ('<svg viewBox="0 0 24 24" width="22" height="22" fill="none" stroke="currentColor" stroke-width="1.8" '
        'stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">'
        '<path d="M13 21H6a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h8l5 5v3"/><path d="M14 3v5h5"/>'
        '<g stroke="#c2410c"><circle cx="17" cy="17" r="2.4"/>'
        '<path d="M17 12.8v1.8M17 19.4v1.8M12.8 17h1.8M19.4 17h1.8M14 14l1.3 1.3M18.7 18.7L20 20'
        'M20 14l-1.3 1.3M15.3 18.7L14 20"/></g></svg>')

ICONS = [
    '<path d="M9 4C6 4 7 11 4 12c3 1 2 8 5 8"/><circle cx="19" cy="6" r="2"/><circle cx="19" cy="18" r="2"/>'
    '<circle cx="14" cy="12" r="2"/><path d="M17 6h-3v4M17 18h-3v-4M16 12h5"/>',
    '<path d="M12 3l8 4v5M12 3L4 7v10l8 4 2-1M4 7l8 4 8-4M12 11v10"/>'
    '<rect x="15" y="16" width="7" height="6" rx="1"/><path d="M16.5 16v-1.5a2 2 0 0 1 4 0V16"/>',
    '<path d="M3 8h4V5h4v3h4v3H3zM3 14l9 4 9-4M3 18l9 4 9-4"/>',
]

# Sections below the hero. Each item of "steps" is (title, text, command).
MORE = {
    "en": {
        "desktop": ("Graphical programs", "A Linux desktop in a Windows window",
                    "<code>run --gui</code> shows Linux programs as native Windows windows, with keyboard, mouse and "
                    "clipboard, and runs whole desktops: below is XFCE of Alpine, in a container. No VNC, no X server "
                    "to install, no virtual machine: Elfo speaks Wayland and X11 itself. Drawing is done in software; "
                    "sound plays through Windows; with <code>--gpus all</code>, Vulkan and OpenGL run on the graphics card.",
                    "XFCE desktop running in an Elfo container on Windows", "How to build it"),
        "run": ("What runs", "Real software, unmodified", "Official Linux images, run by Elfo on this machine. "
                "Each command below was executed and answered."),
        "speed": ("Benchmarks", "Measured, not promised", "Same binaries on both sides: Elfo on Windows and Docker on "
                  "a WSL2 virtual machine, on the same PC."),
        "start": ("How to start", "Three commands", [
            ("Build", "Elfo is one Rust binary. No service, no driver, no virtual machine to turn on."),
            ("Bring an image", "Pull from a registry or load what Docker saved."),
            ("Run", "The same commands and Compose files you already use."),
        ]),
        "docker": ("Docker compatibility", "The workflow you already know",
                   "Elfo follows Docker's behavior. What still differs is written down, with the reason.",
                   "See what differs"),
        "cta": ("Run your first container", "No virtual machine to install, configure or keep in memory."),
        "foot": "Linux x86-64 containers on Windows, written in Rust.",
    },
    "pt": {
        "desktop": ("Programas gráficos", "Um desktop Linux numa janela do Windows",
                    "<code>run --gui</code> mostra programas Linux como janelas nativas do Windows, com teclado, mouse "
                    "e área de transferência, e roda desktops inteiros: abaixo está o XFCE do Alpine, num contêiner. "
                    "Sem VNC, sem servidor X para instalar, sem máquina virtual: o próprio Elfo fala Wayland e X11. "
                    "O desenho é feito por software; o som toca pelo Windows; com <code>--gpus all</code>, Vulkan e OpenGL rodam na placa de vídeo.",
                    "Desktop XFCE rodando num contêiner do Elfo no Windows", "Como montar"),
        "run": ("O que roda", "Software de verdade, sem modificação", "Imagens Linux oficiais, executadas pelo Elfo "
                "nesta máquina. Cada comando abaixo foi executado e respondeu."),
        "speed": ("Benchmarks", "Medido, não prometido", "Os mesmos binários dos dois lados: Elfo no Windows e Docker "
                  "numa máquina virtual WSL2, no mesmo PC."),
        "start": ("Como começar", "Três comandos", [
            ("Compile", "O Elfo é um único binário em Rust. Sem serviço, sem driver, sem máquina virtual para ligar."),
            ("Traga uma imagem", "Baixe de um registro ou carregue o que o Docker salvou."),
            ("Execute", "Os mesmos comandos e arquivos Compose que você já usa."),
        ]),
        "docker": ("Compatibilidade Docker", "O fluxo que você já conhece",
                   "O Elfo segue o comportamento do Docker. O que ainda difere está escrito, com o motivo.",
                   "Ver o que difere"),
        "cta": ("Rode seu primeiro contêiner", "Sem máquina virtual para instalar, configurar ou manter na memória."),
        "foot": "Contêineres Linux x86-64 no Windows, escrito em Rust.",
    },
    "es": {
        "desktop": ("Programas gráficos", "Un escritorio Linux en una ventana de Windows",
                    "<code>run --gui</code> muestra programas Linux como ventanas nativas de Windows, con teclado, ratón "
                    "y portapapeles, y ejecuta escritorios completos: abajo está XFCE de Alpine, en un contenedor. Sin "
                    "VNC, sin servidor X que instalar, sin máquina virtual: el propio Elfo habla Wayland y X11. El "
                    "dibujo se hace por software; el sonido sale por Windows; con <code>--gpus all</code>, Vulkan y OpenGL corren en la tarjeta gráfica.",
                    "Escritorio XFCE en un contenedor de Elfo en Windows", "Cómo montarlo"),
        "run": ("Qué se ejecuta", "Software real, sin modificar", "Imágenes Linux oficiales, ejecutadas por Elfo en "
                "esta máquina. Cada comando de abajo se ejecutó y respondió."),
        "speed": ("Benchmarks", "Medido, no prometido", "Los mismos binarios en ambos lados: Elfo en Windows y Docker "
                  "en una máquina virtual WSL2, en el mismo PC."),
        "start": ("Cómo empezar", "Tres comandos", [
            ("Compile", "Elfo es un único binario en Rust. Sin servicio, sin controlador, sin máquina virtual."),
            ("Traiga una imagen", "Descárguela de un registro o cargue lo que guardó Docker."),
            ("Ejecute", "Los mismos comandos y archivos Compose que ya usa."),
        ]),
        "docker": ("Compatibilidad Docker", "El flujo que ya conoce",
                   "Elfo sigue el comportamiento de Docker. Lo que aún difiere está escrito, con el motivo.",
                   "Ver qué difiere"),
        "cta": ("Ejecute su primer contenedor", "Sin máquina virtual que instalar, configurar o mantener en memoria."),
        "foot": "Contenedores Linux x86-64 en Windows, escrito en Rust.",
    },
    "zh": {
        "desktop": ("图形程序", "Windows 窗口里的 Linux 桌面",
                    "<code>run --gui</code> 把 Linux 程序显示为原生 Windows 窗口，支持键盘、鼠标和剪贴板，还能运行整个桌面："
                    "下图是容器里的 Alpine XFCE。不用 VNC，不用安装 X 服务器，也不用虚拟机：Elfo 自己实现了 Wayland 和 X11。"
                    "画面由软件绘制，声音通过 Windows 播放，使用 <code>--gpus all</code> 时，Vulkan 和 OpenGL 在显卡上运行。",
                    "Windows 上 Elfo 容器中运行的 XFCE 桌面", "如何构建"),
        "run": ("能运行什么", "真实软件，无需修改", "由 Elfo 在本机运行的官方 Linux 镜像。下面的每条命令都实际执行并得到了响应。"),
        "speed": ("性能测试", "实测数据，不靠承诺", "两边使用相同的二进制文件：Windows 上的 Elfo 与 WSL2 虚拟机中的 Docker，在同一台电脑上。"),
        "start": ("如何开始", "三条命令", [
            ("编译", "Elfo 是一个 Rust 二进制文件。无需服务、驱动或虚拟机。"),
            ("获取镜像", "从镜像仓库拉取，或加载 Docker 导出的文件。"),
            ("运行", "沿用你现在的命令和 Compose 文件。"),
        ]),
        "docker": ("Docker 兼容性", "你熟悉的用法", "Elfo 遵循 Docker 的行为。仍然不同之处都写明了原因。", "查看差异"),
        "cta": ("运行你的第一个容器", "无需安装、配置虚拟机，也不必让它常驻内存。"),
        "foot": "Windows 上的 Linux x86-64 容器，用 Rust 编写。",
    },
}
