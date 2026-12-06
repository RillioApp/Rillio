// Copyright (C) 2017-2026 Smart code 203358507

/**
 * Asks before AI subtitles download their model (about 850 MB; nothing is
 * fetched without the viewer's yes). Names what downloads and its size, and
 * shows the download's progress in place once the viewer says yes. Hiding a
 * running download keeps it going: the AI row in the subtitles menu shows its
 * percentage. Taken from the `ai-subtitles` branch, one model instead of packs.
 */

import React from 'react';
import { useTranslation } from 'react-i18next';
import { Button, Dialog, DialogContent, DialogDescription, DialogTitle } from 'rillio/components/ui';

export type AiModelsRequest = {
    // Bytes still to download.
    bytes: number,
    installing: boolean,
    // 0..1 while installing.
    progress: number | null,
    error: string | null,
};

type Props = {
    request: AiModelsRequest | null,
    onDownload: () => void,
    onCancel: () => void,
};

const GIGABYTE = 1e9;
const MEGABYTE = 1e6;

const size = (bytes: number) => bytes >= GIGABYTE ? `${(bytes / GIGABYTE).toFixed(1)} GB` : `${Math.max(1, Math.round(bytes / MEGABYTE))} MB`;

const AiModelsDialog = ({ request, onDownload, onCancel }: Props) => {
    const { t } = useTranslation();
    const percent = Math.round((request?.progress ?? 0) * 100);
    return (
        <Dialog open={request !== null} onOpenChange={(open) => { if (!open) onCancel(); }}>
            <DialogContent className={'flex w-full max-w-sm flex-col gap-4'}>
                <DialogTitle className={'text-base font-semibold text-fg'}>{t('SUBTITLES_AI_MODELS_TITLE')}</DialogTitle>
                <DialogDescription className={'text-sm text-fg-muted'}>{t('SUBTITLES_AI_MODELS_DETAIL')}</DialogDescription>
                <div className={'flex items-center justify-between py-2 text-sm'}>
                    <span className={'text-fg'}>{t('SUBTITLES_AI_MODEL_SPEECH')}</span>
                    <span className={'tabular-nums text-fg-muted'}>{size(request?.bytes ?? 0)}</span>
                </div>
                {
                    request?.installing ?
                        <div className={'flex flex-col gap-2'}>
                            <div className={'h-1.5 overflow-hidden rounded-full bg-surface-hover'}>
                                <div className={'h-full rounded-full bg-primary transition-[width]'} style={{ width: `${percent}%` }} />
                            </div>
                            <span className={'text-xs tabular-nums text-fg-muted'}>{t('SUBTITLES_AI_MODELS_DOWNLOADING', { percent })}</span>
                        </div>
                        :
                        null
                }
                {request?.error ? <div className={'rounded-lg bg-danger/10 px-3 py-2 text-sm text-danger'}>{request.error}</div> : null}
                <div className={'flex justify-end gap-2'}>
                    <Button variant={'ghost'} onClick={onCancel}>{t(request?.installing ? 'SUBTITLES_AI_MODELS_HIDE' : 'SUBTITLES_AI_MODELS_NOT_NOW')}</Button>
                    <Button onClick={onDownload} disabled={request?.installing === true}>
                        {t('SUBTITLES_AI_MODELS_DOWNLOAD', { size: size(request?.bytes ?? 0) })}
                    </Button>
                </div>
            </DialogContent>
        </Dialog>
    );
};

export default AiModelsDialog;
