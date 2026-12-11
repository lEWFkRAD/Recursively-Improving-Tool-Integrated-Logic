'use strict';

// Windows AppUserModelIDs. The taskbar groups windows, pins, jump lists and
// toast notifications by this ID, so a Start-menu or desktop shortcut must
// carry the same ID (System.AppUserModel.ID) as the running process, or a
// pinned icon and the open window show up as two separate taskbar buttons.
// Keep these stable: changing them orphans existing pins.
const APP_USER_MODEL_ID = 'com.onyxisystems.modesty';
const WIDGET_APP_USER_MODEL_ID = 'com.onyxisystems.modesty.widget';
const HOLOGRAM_APP_USER_MODEL_ID = 'com.onyxisystems.modesty.hologram';

module.exports = {
  APP_USER_MODEL_ID,
  WIDGET_APP_USER_MODEL_ID,
  HOLOGRAM_APP_USER_MODEL_ID,
};
