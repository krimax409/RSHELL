"""Private Wayland proof for current hitboxes, reopen, and launcher entrypoints."""
import re
from contextlib import contextmanager

from bench_classic_parity import H, W, native_lab_env
from ui_classic_center_secondary import C, MOTION, PRESENT, DISCARDED, Interactions, check
from ui_classic_center_smoke import fixtures, installed_cli
from ui_lab import is_socket, open_lab

OUTPUT = "HEADLESS-1"
BAR = re.compile(r"^classic-bar output=(\S+) visible=(true|false) t_ns=\d+(?: |$)")


def current_button(data, output, kind):
    """Only the newest complete commit on this output, genuinely presented.
    Pending/new hidden/dropped frames invalidate older visible hitboxes.
    """
    shown = {int(s) for s,_ in PRESENT.findall(data)}
    dropped = {int(s) for s in DISCARDED.findall(data)}
    hit = re.compile(rf"^classic-center-button {kind} x={C} y={C} w={C} h={C}$")
    seq = current = coords = None
    trimmed = data.rpartition("\n")[0]
    for line in trimmed.splitlines():
        if f := MOTION.match(line):
            if f[2] == "bar" and f[3] == output:
                seq, current, coords = int(f[4]), None, None
            continue
        if seq is None:
            continue
        if m := hit.fullmatch(line):
            x,y,w,h = map(float,m.groups())
            coords = (x+w/2,H-40+y+h/2) if w>0 and h>0 else None
        if b := BAR.match(line):
            if b[1] == output:
                current = (seq, b[2] == "true", coords)
                seq = None
    if seq is None and current is not None:
        token,visible,point = current
        if visible and token in shown and token not in dropped:
            return point


@contextmanager
def lifecycle_lab(args, scale, out):
    cli = installed_cli(args.cli)
    with open_lab(cli,size=(W,H),fixture="bar-worst",pointer=args.pointer,
                  keyboard=args.keyboard,artifacts=out,defer_daemon=True,
                  output_scale=scale,bar={"autohide":False,"seconds":False,"live_preview":"never"}) as lab:
        lab.env.update(native_lab_env(lab))
        lab.env.update(RSHELL_CLASSIC_LAB_CENTER="1",RSHELL_CLASSIC_LAB_TRACE="1")
        lab.env.pop("RSHELL_NATIVE_CENTER",None)
        lab.env.pop("PULSE_SERVER",None)
        fixtures(lab.directory)
        ui=Interactions(lab,cli,OUTPUT,0)
        ui.f10_install()
        lab.shutdown_argv=(cli,"quit","--classic-lab")
        lab.spawn("daemon",cli,"daemon","--classic-lab")
        lab.wait("native IPC",lambda:is_socket(lab.ipc))
        yield lab,cli,ui


def reopen(ui, step):
    ids=set()
    for prefix in ("center-open", "center-reopen"):
        step(prefix+"-current-bar")
        coords=ui.wait("current presented panel button",lambda:current_button(ui.read(),OUTPUT,"panel"))
        mark=ui.mark()
        step(prefix+"-click-request")
        ui.click(*coords)
        step(prefix+"-popup-id")
        popup=ui.wait("new Center placement after click",
                      lambda:re.search(r"^classic-center-placement id=(\d+) ",ui.read(mark),re.M))
        n=int(popup[1])
        check(n not in ids,"destroyed popup ID was reused")
        ids.add(n)
        step(prefix+"-popup-commit")
        frame=ui.wait("committed same Center System popup",
                      lambda:re.search(rf"^classic-center-frame id={n} seq=(\d+) tab=System ",ui.read(mark),re.M))
        check(int(frame[1])>0,"invalid popup commit receipt")
        step(prefix+"-popup-present")
        def shown():
            data=ui.read(mark)
            a=set(re.findall(rf"^classic-center-frame id={n} seq=(\d+) tab=System ",data,re.M))
            return a & ({s for s,_ in PRESENT.findall(data)}-set(DISCARDED.findall(data)))
        ui.wait("presented same Center popup on primary",shown)
        step(prefix+"-keyboard-focus")
        ui.wait("scoped keyboard focus after click",
                lambda:re.search(r"^classic-tray-keyboard focused=true$",ui.read(mark),re.M))
        check(not re.search(rf"^classic-center-close id={n}$",ui.read(mark),re.M),
              "popup closed before focus proof")
        mark=ui.mark()
        step(prefix+"-close")
        ui.key("Escape")
        ui.require_center_exit(n,mark)
    return {"two_fresh_popup_ids":True,"close_reopen":True,
            "click_action_confirmed_by_same_popup":True,"presented":True,"keyboard_focus":True,
            "bar_autohide":False}
