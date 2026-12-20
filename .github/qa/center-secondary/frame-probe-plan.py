"""Fixed same-runner diagnostic sweep. Never an app focus or presentation gate."""
BANDS = ((26_000, 27_000, 28_000), (31_000, 31_500, 32_000))
DITHER_US = (0, 5_556, 11_111)
MIN_EARLY = 3

def sweep():
    # Three dither values before physical F10. Each of six F10→t offsets is
    # independently tried at each nominal dither, mixing fast/slow bands.
    # This is not a claim that the actual compositor phase has been locked.
    result = []
    for p, dither in enumerate(DITHER_US):
        for j in range(len(BANDS[0])):
            i = (p+j) % len(BANDS[0])
            first = (p+j) % len(BANDS)
            for band in (first,1-first):
                result.append((band,BANDS[band][i],dither))
    return tuple(result)
