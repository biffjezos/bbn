// ============================================================
// api-errors.js — user-facing server errors, translated
//
// The API answers with { error: "English text", code?: "CODE" }. Messages a normal
// user can actually run into are mapped to the language file here; internal ones
// (admin checks, malformed requests, ...) are shown as sent, in English.
//
// Lookup order: the `code` (stable), then the exact English text.
// Keys are written as literal strings in each call, so the key coverage test can see them.
// ============================================================

import { t } from './i18n.js';

const BY_CODE = {
  REGISTRATION_CLOSED:      () => t('errors.registration_closed.error'),
  APP_CLOSED:               () => t('errors.app_closed.error'),
  SETUP_CODE_INVALID:       () => t('errors.setup_code_invalid.error'),
  SETUP_LOCKED:             () => t('errors.setup_locked.error'),
  INVALID_CURRENT_PASSWORD: () => t('auth.current_password_wrong.error'),
  ACCOUNT_NOT_VERIFIED:     () => t('errors.account_not_verified.error'),
  API_ACCESS_NOT_ALLOWED:   () => t('errors.api_access_not_allowed.error'),
  SESSION_LIMIT:            () => t('errors.session_try_again.error'),
  SESSION_STORE:            () => t('errors.session_try_again.error'),
  SESSION_BUSY:             () => t('errors.session_try_again.error'),
  TOKEN_REVOKED:            () => t('errors.session_expired.error'),
  TOKEN_INVALID:            () => t('errors.session_expired.error'),
  NO_TOKEN:                 () => t('errors.session_expired.error'),
  REGISTERED_REQUIRED:      () => t('errors.registered_required.error'),
};

const BY_TEXT = {
  // account and login
  'Email already in use.':                                         () => t('errors.email_in_use.error'),
  'Invalid credentials.':                                          () => t('errors.invalid_credentials.error'),
  'Current password is incorrect.':                                () => t('auth.current_password_wrong.error'),
  'Registration is closed until an administrator has been set up.': () => t('errors.registration_closed.error'),
  'Nickname must be 2–32 characters.':                             () => t('errors.nickname_length.error'),
  'Age must be 18–120.':                                           () => t('errors.age_range.error'),
  'Age must be 18-120.':                                           () => t('errors.age_range.error'),
  'Venue name must be 2–64 characters.':                           () => t('errors.venue_name_length.error'),
  'venueName must be 2–64 characters.':                            () => t('errors.venue_name_length.error'),
  'Nothing to update.':                                            () => t('errors.nothing_to_update.error'),
  'No changes provided.':                                          () => t('errors.nothing_to_update.error'),
  'mapZoom must be 1–19.':                                         () => t('errors.map_zoom_range.error'),
  'Login session expired or not found.':                           () => t('errors.login_session_expired.error'),
  'Password change session expired or not found.':                 () => t('errors.password_session_expired.error'),
  'Password change is not available for this account.':           () => t('errors.password_change_unavailable.error'),
  'Too many attempts. Try again later.':                           () => t('errors.too_many_attempts.error'),
  // session
  'Token revoked.':                                                () => t('errors.session_expired.error'),
  'Token invalid or expired.':                                     () => t('errors.session_expired.error'),
  'No token provided.':                                            () => t('errors.session_expired.error'),
  'Invalid token.':                                                () => t('errors.session_expired.error'),
  'Registered account required.':                                  () => t('errors.registered_required.error'),
  // rate limits and availability
  'Too many requests.':                                            () => t('errors.too_many_requests.error'),
  'Rate limit exceeded. Please wait a moment.':                    () => t('errors.rate_limit.error'),
  'Message rate limit exceeded.':                                  () => t('errors.message_rate_limit.error'),
  'Service unavailable. Try again shortly.':                       () => t('errors.service_unavailable.error'),
  'Tier service unavailable. Try again shortly.':                  () => t('errors.service_unavailable.error'),
  'Service unavailable.':                                          () => t('errors.service_unavailable.error'),
  'Could not reach messaging service.':                            () => t('errors.messaging_unreachable.error'),
  'Internal error.':                                               () => t('errors.internal.error'),
  'DB error.':                                                     () => t('errors.internal.error'),
  'Not found.':                                                    () => t('errors.not_found.error'),
  'User not found.':                                               () => t('errors.user_not_found.error'),
  // messaging
  'You must be sharing your location to send messages.':           () => t('errors.sharing_location_required.error'),
  'You cannot message this user.':                                 () => t('errors.cannot_message.error'),
  'You are too far away to message this user.':                    () => t('errors.too_far.error'),
  'Recipient is out of range.':                                    () => t('errors.recipient_out_of_range.error'),
  'Both users must have each other as favourites to message.':     () => t('errors.mutual_favourites_required.error'),
  'Recipient not found.':                                          () => t('errors.recipient_not_found.error'),
  'Message must be a valid E2EE ciphertext envelope.':             () => t('errors.message_not_encrypted.error'),
  'Message not found.':                                            () => t('errors.message_not_found.error'),
  'Not your message.':                                             () => t('errors.not_your_message.error'),
  // favourites, blocks, notifications
  'Already in favourites.':                                        () => t('errors.already_favourite.error'),
  'Cannot favourite yourself.':                                    () => t('errors.cannot_favourite_self.error'),
  'Favourite not found.':                                          () => t('errors.favourite_not_found.error'),
  'Cannot block yourself.':                                        () => t('errors.cannot_block_self.error'),
  'User is already blocked.':                                      () => t('errors.already_blocked.error'),
  'Block not found.':                                              () => t('errors.block_not_found.error'),
  'Notification not found.':                                       () => t('errors.notification_not_found.error'),
  // location and venues
  'Venue accounts have a fixed location.':                         () => t('errors.venue_fixed_location.error'),
  'Valid lat and lon required.':                                   () => t('errors.location_invalid.error'),
  'Venue limit reached.':                                          () => t('errors.venue_limit.error'),
  'Not your venue.':                                               () => t('errors.not_your_venue.error'),
  'Venue not found.':                                              () => t('errors.venue_not_found.error'),
};

// data: the parsed JSON error body. fallback: used when it has no text.
export function apiErrorMessage(data, fallback = '') {
  const byCode = data && BY_CODE[data.code];
  if (byCode) return byCode();
  const text = data && typeof data.error === 'string' ? data.error : '';
  const byText = BY_TEXT[text];
  if (byText) return byText();
  return text || fallback;
}
