"""Private diagnostics: cumulative process clock, stable thread schedstats, and tick control."""
from collections import defaultdict
from pathlib import Path
import ctypes
import os
import time


ROOT = Path('/proc')
HZ = os.sysconf('SC_CLK_TCK')
_clockid = ctypes.CDLL(None).clock_getcpuclockid
_clockid.argtypes = (ctypes.c_int, ctypes.POINTER(ctypes.c_int))
_clockid.restype = ctypes.c_int


def _process_time_ns(pid):
    ident = ctypes.c_int()
    err = _clockid(pid, ctypes.byref(ident))
    if err:
        raise OSError(err, os.strerror(err))
    return time.clock_gettime_ns(ident.value)


def _status(stat):
    fields = stat.read_text().rsplit(')', 1)[1].split()
    return int(fields[19]), int(fields[11])+int(fields[12]), int(fields[1])


def _exact_member(group, pid):
    members = {int(p) for p in (group / 'cgroup.procs').read_text().split()}
    if members != {pid}:
        raise RuntimeError('Exact phase scope needs one hosted cgroup member')
    return _status(ROOT / str(pid) / 'stat')


def counts(pid, *, detailed=False, group):
    visit = ROOT / str(pid)
    starttime, process_ticks, _ = _exact_member(group, pid)
    low = time.monotonic_ns()
    process = _process_time_ns(pid)
    at = time.monotonic_ns()
    ps = sorted((visit/'task').iterdir())
    if not ps or any((t/'children').read_text().strip() for t in ps):
        raise RuntimeError('Expected only the private RSHELL process, without live child helpers')
    out = {'t_ns':at,'cpu_process_ns':process,'cpu_usage_usec':process//1000,
           'daemon_cpu_usec':process//1000,'daemon_start_ticks':starttime,'process_ticks':process_ticks,
           'pids':[pid],'pid_start_ticks':{str(pid):starttime},'cpu_clock_before_ns':low,
           'scope':'single verified RSHELL member in the hosted accounting cgroup'}
    if detailed:
        details={}
        for p in ps:
            ident,ticks,_ = _status(p/'stat')
            cns,queued,contexts = map(int,(p/'schedstat').read_text().split())
            name=(p/'comm').read_text().strip()
            if ident != _status(p/'stat')[0]:
                raise RuntimeError('Thread snapshot changed identity')
            details[(p.name,ident)] = (name,cns,ticks,queued,contexts)
        out['threads'] = details
    if _exact_member(group, pid)[0] != starttime:
        raise RuntimeError('RSHELL process changed during measurement')
    out['cpu_snapshot_finish_ns']=time.monotonic_ns()
    return out


def delta(a,b):
    if a['pids']!=b['pids'] or a['daemon_start_ticks']!=b['daemon_start_ticks']:
        raise RuntimeError('not the same RSHELL process')
    cpu=b['cpu_process_ns']-a['cpu_process_ns']
    ticks=b['process_ticks']-a['process_ticks']
    if cpu < 0 or ticks < 0:
        raise RuntimeError('process CPU clock moved backwards')
    first,last=a['threads'],b['threads']
    running=defaultdict(lambda:{'runtime_ns':0,'ticks':0,'count':0,'queues_ns':0,'scheduled_times':0})
    for key in first.keys() & last.keys():
        old,now=first[key],last[key]
        if old[0]!=now[0] or any(x>y for x,y in zip(old[1:],now[1:])):
            raise RuntimeError('thread clock or name changed')
        name=now[0]
        for k,pos in [('runtime_ns',1),('ticks',2),('queues_ns',3),('scheduled_times',4)]:
            running[name][k]+=now[pos]-old[pos]
        running[name]['count']+=1
    matched=sum(x['runtime_ns'] for x in running.values())
    spread=[x['cpu_snapshot_finish_ns']-x['cpu_clock_before_ns'] for x in (a,b)]
    ticks_equivalent_ns=ticks*1e9/HZ
    return {'cpu_ns':cpu,'wall_ns':b['t_ns']-a['t_ns'],'ticks':ticks,'hz':HZ,
            'ticks_minus_precise_ns':ticks_equivalent_ns-cpu,
            'thread_cpu_ns':matched,'unmatched_cpu_ns':cpu-matched,
            'same_stable_threads':set(first)==set(last),'start_count':len(first),'end_count':len(last),
            'snapshot_spread_ns':spread,'thread_names':dict(running)}
