import { initReactI18next } from 'react-i18next';
import i18n, { initI18n } from '../../shared/i18n';

i18n.use(initReactI18next);

void initI18n({ lng: 'zh-CN' });

export default i18n;
