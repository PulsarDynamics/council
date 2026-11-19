// Svelte actions for accessible post-interaction form validation
// (`validate-input-after-interaction`) and progressive modal light-dismiss
// (`dialog`).

import type { ActionReturn } from 'svelte/action';

type FormControl = HTMLInputElement | HTMLSelectElement | HTMLTextAreaElement;

interface InteractionState {
	hasInteracted: boolean;
	hasBlurred: boolean;
}

const dirtyByControl = new WeakMap<FormControl, InteractionState>();
const flaggedControls = new WeakSet<FormControl>();
const announcedControls = new WeakSet<FormControl>();

let sharedAnnouncer: HTMLDivElement | null = null;
let announceTimer: ReturnType<typeof setTimeout> | undefined;
let announcedControl: FormControl | null = null;

function isFormControl(target: EventTarget | null): target is FormControl {
	return (
		target instanceof HTMLInputElement ||
		target instanceof HTMLSelectElement ||
		target instanceof HTMLTextAreaElement
	);
}

function getAnnouncer(): HTMLDivElement | null {
	if (typeof document === 'undefined') return null;
	if (!sharedAnnouncer || !sharedAnnouncer.isConnected) {
		sharedAnnouncer = document.createElement('div');
		sharedAnnouncer.setAttribute('aria-live', 'polite');
		sharedAnnouncer.className = 'visually-hidden';
		document.body.append(sharedAnnouncer);
	}
	return sharedAnnouncer;
}

function linkError(el: FormControl, shown: boolean) {
	const errorId = el.dataset.error;
	if (!errorId) return;
	const ids = (el.getAttribute('aria-describedby') ?? '')
		.split(/\s+/)
		.filter((id) => id && id !== errorId);
	if (shown) ids.push(errorId);
	if (ids.length > 0) el.setAttribute('aria-describedby', ids.join(' '));
	else el.removeAttribute('aria-describedby');
}

function spokenText(node: HTMLElement): string {
	const copy = node.cloneNode(true) as HTMLElement;
	copy.querySelectorAll('[aria-hidden="true"]').forEach((n) => n.remove());
	copy.querySelectorAll('[role="img"][aria-label]').forEach((n) => {
		const label = n.getAttribute('aria-label') ?? '';
		n.replaceWith(`${label}: `);
	});
	return (copy.textContent ?? '').replace(/\s+/g, ' ').trim();
}

function announceError(el: FormControl) {
	const errorId = el.dataset.error;
	if (!errorId) return;
	const errorEl = document.getElementById(errorId);
	const announcer = getAnnouncer();
	if (!errorEl || !announcer) return;

	const firstLabel = el.labels?.[0];
	const prefix = firstLabel ? `${spokenText(firstLabel)}: ` : '';
	if (announceTimer !== undefined) clearTimeout(announceTimer);
	announcer.textContent = '';
	announcedControl = el;
	announceTimer = setTimeout(() => {
		announcer.textContent = prefix + spokenText(errorEl);
	}, 500);
}

/**
 * Enhances a `<form>` so validation styling (`:user-invalid` + fallback class)
 * and `aria-invalid` / `aria-describedby` error feedback only activate after
 * the user has blurred a modified control or attempted to submit.
 */
export function afterInteractionValidation(form: HTMLFormElement): ActionReturn {
	const supportsUserInvalid =
		typeof CSS !== 'undefined' &&
		typeof CSS.supports === 'function' &&
		CSS.supports('selector(:user-invalid)');

	const controls = () =>
		Array.from(form.querySelectorAll<FormControl>('input, select, textarea'));

	const syncAria = (el: FormControl, shouldAnnounce = false) => {
		const invalid = supportsUserInvalid
			? el.matches(':user-invalid')
			: el.classList.contains('user-invalid-fallback');
		if (invalid) {
			if (shouldAnnounce && !announcedControls.has(el)) {
				announceError(el);
				announcedControls.add(el);
			}
			el.setAttribute('aria-invalid', 'true');
			linkError(el, true);
			flaggedControls.add(el);
		} else if (flaggedControls.has(el) || el.getAttribute('aria-invalid') !== 'true') {
			el.setAttribute('aria-invalid', 'false');
			linkError(el, false);
			flaggedControls.delete(el);
			announcedControls.delete(el);
			if (announcedControl === el && sharedAnnouncer) {
				if (announceTimer !== undefined) clearTimeout(announceTimer);
				sharedAnnouncer.textContent = '';
			}
		}
	};

	const updateFallbackClasses = (el: FormControl) => {
		const valid = el.validity.valid;
		el.classList.toggle('user-invalid-fallback', !valid);
		el.classList.toggle('user-valid-fallback', valid);
	};

	for (const el of controls()) syncAria(el);

	const onBlur = (e: Event) => {
		if (!isFormControl(e.target)) return;
		if (!supportsUserInvalid) {
			const st = dirtyByControl.get(e.target) ?? { hasInteracted: false, hasBlurred: false };
			st.hasBlurred = true;
			dirtyByControl.set(e.target, st);
			if (st.hasInteracted) updateFallbackClasses(e.target);
		}
		syncAria(e.target, true);
	};

	const onInput = (e: Event) => {
		if (!isFormControl(e.target)) return;
		if (!supportsUserInvalid) {
			const st = dirtyByControl.get(e.target) ?? { hasInteracted: false, hasBlurred: false };
			st.hasInteracted = true;
			dirtyByControl.set(e.target, st);
			if (st.hasBlurred) updateFallbackClasses(e.target);
		}
		if (e.target.hasAttribute('aria-invalid')) syncAria(e.target);
	};

	const onChange = (e: Event) => {
		if (!isFormControl(e.target)) return;
		if (!supportsUserInvalid) {
			const st = dirtyByControl.get(e.target) ?? { hasInteracted: false, hasBlurred: false };
			st.hasInteracted = true;
			st.hasBlurred = true;
			dirtyByControl.set(e.target, st);
			updateFallbackClasses(e.target);
		}
		syncAria(e.target, true);
	};

	const onInvalid = (e: Event) => {
		if (!isFormControl(e.target)) return;
		if (!supportsUserInvalid) {
			dirtyByControl.set(e.target, { hasInteracted: true, hasBlurred: true });
			updateFallbackClasses(e.target);
		}
		announcedControls.add(e.target);
		syncAria(e.target);
	};

	const onReset = () => {
		setTimeout(() => {
			for (const el of controls()) {
				dirtyByControl.delete(el);
				el.classList.remove('user-invalid-fallback', 'user-valid-fallback');
				syncAria(el);
			}
		});
	};

	form.addEventListener('blur', onBlur, true);
	form.addEventListener('input', onInput);
	form.addEventListener('change', onChange, true);
	form.addEventListener('invalid', onInvalid, true);
	form.addEventListener('reset', onReset, true);

	return {
		destroy() {
			form.removeEventListener('blur', onBlur, true);
			form.removeEventListener('input', onInput);
			form.removeEventListener('change', onChange, true);
			form.removeEventListener('invalid', onInvalid, true);
			form.removeEventListener('reset', onReset, true);
		}
	};
}

/**
 * Progressive fallback for `<dialog closedby="any">` on browsers that do not
 * yet implement the `closedBy` property natively. Checks pointer coordinates
 * on both pointerdown and pointerup so text selection drags never dismiss.
 */
export function lightDismissDialog(dialog: HTMLDialogElement): ActionReturn {
	if (typeof HTMLDialogElement === 'undefined' || 'closedBy' in HTMLDialogElement.prototype) {
		return {};
	}

	const isOutside = (e: PointerEvent) => {
		const rect = dialog.getBoundingClientRect();
		return (
			e.clientX < rect.left ||
			e.clientX > rect.right ||
			e.clientY < rect.top ||
			e.clientY > rect.bottom
		);
	};

	let pressedOutside = false;

	const onPointerDown = (e: PointerEvent) => {
		pressedOutside = isOutside(e);
	};
	const onPointerUp = (e: PointerEvent) => {
		if (pressedOutside && isOutside(e)) dialog.close();
		pressedOutside = false;
	};

	dialog.addEventListener('pointerdown', onPointerDown);
	dialog.addEventListener('pointerup', onPointerUp);

	return {
		destroy() {
			dialog.removeEventListener('pointerdown', onPointerDown);
			dialog.removeEventListener('pointerup', onPointerUp);
		}
	};
}
