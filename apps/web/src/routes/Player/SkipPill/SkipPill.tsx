// Copyright (C) 2017-2026 Smart code 203358507

/**
 * The skip-intro/outro pill. Appears while the playhead is inside a known
 * segment (see skipIntro/) and seeks past it on click - manual, Netflix-style;
 * nothing is ever skipped without the user asking.
 *
 * Lives in the player's prompt region (PromptStack), which places it, and stays
 * there while the chrome is hidden: the whole point is being clickable when the
 * chrome has faded out mid-intro. Player-glass family material: black-alpha +
 * blur, never a white lift over video.
 */

import React from 'react';
import { Button } from 'rillio/components/ui/button';
import { skipLabel, type SkipSegment } from '../skipIntro';

type Props = {
    segment: SkipSegment;
    onSkip: (segment: SkipSegment) => void;
};

const SkipPill = ({ segment, onSkip }: Props) => {
    return (
        <Button
            variant="ghost"
            title={skipLabel(segment.kind)}
            onClick={() => onSkip(segment)}
            className={'h-9 rounded-full border border-line bg-glass-panel px-4 text-sm font-semibold text-ice backdrop-blur-(--glass-blur) hover:bg-white/10'}
        >
            {skipLabel(segment.kind)}
        </Button>
    );
};

export default SkipPill;
